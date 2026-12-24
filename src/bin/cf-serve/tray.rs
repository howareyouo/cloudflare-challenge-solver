use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetSystemMetrics, HICON, LoadIconW,
  MessageBoxW, PostMessageW, RegisterClassExW, SetForegroundWindow, ShowWindow, TrackPopupMenu, TranslateMessage, IDI_APPLICATION, LR_DEFAULTCOLOR, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MF_SEPARATOR, MF_STRING,
  MSG, SM_CXSMICON, SM_CYSMICON, SW_HIDE, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW,
};

const CLASS_NAME: &str = "cf-serve-tray";
const WM_TRAY: u32 = WM_APP + 1;
const ID_OPEN: usize = 1;
const ID_EXIT: usize = 2;
const ICON: &[u8] = include_bytes!("../../../images/cf-serve.ico");

static TRAY_URL: OnceLock<Vec<u16>> = OnceLock::new();

/// 双击启动: 进程独占控制台 (无父进程) 且控制台窗口可见.
pub fn launched_from_explorer() -> bool {
  let mut processes = [0u32; 4];
  let count = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) };
  count <= 1 && !unsafe { GetConsoleWindow() }.is_null()
}

pub fn hide_console() {
  let window = unsafe { GetConsoleWindow() };
  if !window.is_null() {
    unsafe { ShowWindow(window, SW_HIDE) };
  }
}

pub fn error_box(message: &str) {
  let message = wide(message);
  let title = wide("cf-serve");
  unsafe { MessageBoxW(null_mut(), message.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR | MB_SETFOREGROUND) };
}

pub fn start(tooltip: String, url: String) {
  let _ = TRAY_URL.set(wide(&url));
  std::thread::Builder::new().name("cf-serve-tray".into()).spawn(move || run(&tooltip)).ok();
}

fn run(tooltip: &str) {
  unsafe {
    let instance = GetModuleHandleW(null());
    let class_name = wide(CLASS_NAME);
    let window_class = WNDCLASSEXW {
      cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
      lpfnWndProc: Some(wndproc),
      hInstance: instance,
      lpszClassName: class_name.as_ptr(),
      ..Default::default()
    };
    RegisterClassExW(&window_class);
    let window_name = wide("cf-serve");
    let window = CreateWindowExW(0, class_name.as_ptr(), window_name.as_ptr(), 0, 0, 0, 0, 0, null_mut(), null_mut(), instance, null());
    if window.is_null() {
      return;
    }
    let custom = load_embedded_icon();
    let icon = custom.unwrap_or_else(|| LoadIconW(null_mut(), IDI_APPLICATION));
    let mut icon_data = notify_data(window, icon);
    copy_wide(&mut icon_data.szTip, tooltip);
    if Shell_NotifyIconW(NIM_ADD, &icon_data) == 0 {
      if let Some(icon) = custom {
        DestroyIcon(icon);
      }
      DestroyWindow(window);
      return;
    }
    let mut message: MSG = std::mem::zeroed();
    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    Shell_NotifyIconW(NIM_DELETE, &icon_data);
    if let Some(icon) = custom {
      DestroyIcon(icon);
    }
    DestroyWindow(window);
  }
}

/// 从内嵌的多尺寸 ico 里挑最接近系统小图标尺寸的一帧, 用 CreateIconFromResourceEx
/// 按目标尺寸创建 (ico 条目是 PNG 压缩, Vista+ 支持). 失败返回 None, 由调用方回退系统图标.
unsafe fn load_embedded_icon() -> Option<HICON> {
  let cx = unsafe { GetSystemMetrics(SM_CXSMICON) };
  let cy = unsafe { GetSystemMetrics(SM_CYSMICON) };
  if ICON.len() < 6 || ICON[2] != 1 {
    return None;
  }
  let count = u16::from_le_bytes([ICON[4], ICON[5]]) as usize;
  let mut best: Option<((i32, i32), usize, usize)> = None;
  for index in 0..count {
    let entry = ICON.get(6 + index * 16..6 + index * 16 + 16)?;
    let width = if entry[0] == 0 { 256 } else { i32::from(entry[0]) };
    let height = if entry[1] == 0 { 256 } else { i32::from(entry[1]) };
    let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
    let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
    if offset.checked_add(size).map_or(true, |end| end > ICON.len()) {
      continue;
    }
    let score = ((width - cx).abs(), (height - cy).abs());
    if best.map_or(true, |(current, _, _)| score < current) {
      best = Some((score, offset, size));
    }
  }
  let (_, offset, size) = best?;
  let icon = unsafe { CreateIconFromResourceEx(ICON.as_ptr().add(offset), size as u32, 1, 0x0003_0000, cx, cy, LR_DEFAULTCOLOR) };
  if icon.is_null() { None } else { Some(icon) }
}

unsafe fn notify_data(window: HWND, icon: HICON) -> NOTIFYICONDATAW {
  NOTIFYICONDATAW {
    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
    hWnd: window,
    uID: 1,
    uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
    uCallbackMessage: WM_TRAY,
    hIcon: icon,
    ..Default::default()
  }
}

unsafe extern "system" fn wndproc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  match message {
    WM_TRAY => {
      match lparam as u32 {
        WM_RBUTTONUP | WM_CONTEXTMENU => unsafe { show_menu(window) },
        WM_LBUTTONDBLCLK => unsafe { open_url(window) },
        _ => {}
      }
      0
    }
    WM_COMMAND => {
      match wparam & 0xFFFF {
        ID_OPEN => unsafe { open_url(window) },
        ID_EXIT => unsafe { exit_tray(window) },
        _ => {}
      }
      0
    }
    _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
  }
}

unsafe fn show_menu(window: HWND) {
  let menu = unsafe { CreatePopupMenu() };
  if menu.is_null() {
    return;
  }
  let open = wide("Open service URL");
  let exit = wide("Exit");
  unsafe {
    AppendMenuW(menu, MF_STRING, ID_OPEN, open.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, ID_EXIT, exit.as_ptr());
  }
  let mut point = unsafe { std::mem::zeroed() };
  unsafe {
    GetCursorPos(&mut point);
    SetForegroundWindow(window);
  }
  let chosen = unsafe { TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, window, null()) };
  unsafe {
    PostMessageW(window, WM_NULL, 0, 0);
    DestroyMenu(menu);
  }
  match chosen as usize {
    ID_OPEN => unsafe { open_url(window) },
    ID_EXIT => unsafe { exit_tray(window) },
    _ => {}
  }
}

unsafe fn open_url(window: HWND) {
  if let Some(url) = TRAY_URL.get() {
    let verb = wide("open");
    unsafe { ShellExecuteW(window, verb.as_ptr(), url.as_ptr(), null(), null(), SW_SHOWNORMAL) };
  }
}

unsafe fn exit_tray(window: HWND) {
  let icon_data = unsafe { notify_data(window, null_mut()) };
  unsafe {
    Shell_NotifyIconW(NIM_DELETE, &icon_data);
    DestroyWindow(window);
  }
  std::process::exit(0);
}

fn wide(text: &str) -> Vec<u16> {
  text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn copy_wide(target: &mut [u16], text: &str) {
  for (slot, unit) in target.iter_mut().zip(text.encode_utf16()) {
    *slot = unit;
  }
}
