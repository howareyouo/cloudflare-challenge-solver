use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Console::{GetConsoleProcessList, GetConsoleWindow};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, MessageBoxW, PostMessageW, RegisterClassExW,
  SetForegroundWindow, ShowWindow, TrackPopupMenu, TranslateMessage, IDI_APPLICATION, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE, SW_SHOWNORMAL, TPM_RETURNCMD,
  TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW,
};

const CLASS_NAME: &str = "cf-serve-tray";
const WM_TRAY: u32 = WM_APP + 1;
const ID_OPEN: usize = 1;
const ID_EXIT: usize = 2;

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
    let mut icon_data = notify_data(window);
    copy_wide(&mut icon_data.szTip, tooltip);
    if Shell_NotifyIconW(NIM_ADD, &icon_data) == 0 {
      DestroyWindow(window);
      return;
    }
    let mut message: MSG = std::mem::zeroed();
    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
      TranslateMessage(&message);
      DispatchMessageW(&message);
    }
    Shell_NotifyIconW(NIM_DELETE, &icon_data);
    DestroyWindow(window);
  }
}

unsafe fn notify_data(window: HWND) -> NOTIFYICONDATAW {
  NOTIFYICONDATAW {
    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
    hWnd: window,
    uID: 1,
    uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
    uCallbackMessage: WM_TRAY,
    hIcon: unsafe { LoadIconW(null_mut(), IDI_APPLICATION) },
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
  let open = wide("打开服务地址");
  let exit = wide("退出");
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
  let icon_data = unsafe { notify_data(window) };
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
