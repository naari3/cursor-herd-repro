//! 環境情報の取得 (読み取りだけ。設定は変えない)。

use windows_sys::Win32::Foundation::{HWND, LPARAM, SYSTEMTIME};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64, OSVERSIONINFOW};
use windows_sys::Win32::System::Threading::GetActiveProcessorCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayoutNameW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, IsWindowVisible, SPI_GETMOUSE, SPI_GETMOUSESPEED, SystemParametersInfoW,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

#[derive(Clone, Debug, Default)]
pub struct EnvInfo {
    pub os_build: String,
    pub cpu: String,
    pub logical_cores: u32,
    pub uptime_hours: f64,
    pub top_level_windows: u32,
    pub visible_top_level_windows: u32,
    pub processes: usize,
    /// ポインターの速度 (1〜20、既定 10)。
    pub mouse_speed: u32,
    /// 「ポインターの精度を高める」が有効か。
    pub mouse_accel: bool,
    pub keyboard_layout: String,
    pub local_time: String,
    pub file_stamp: String,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn reg_string(subkey: &str, value: &str) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(subkey).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]).trim().to_string())
}

fn reg_dword(subkey: &str, value: &str) -> Option<u32> {
    let mut v: u32 = 0;
    let mut len = 4u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(subkey).as_ptr(),
            wide(value).as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut v).cast(),
            &mut len,
        )
    };
    (rc == 0).then_some(v)
}

unsafe extern "system" fn count_window(hwnd: HWND, lparam: LPARAM) -> i32 {
    let counts = unsafe { &mut *(lparam as *mut (u32, u32)) };
    counts.0 += 1;
    if unsafe { IsWindowVisible(hwnd) } != 0 {
        counts.1 += 1;
    }
    1
}

pub fn collect(process_count: usize) -> EnvInfo {
    let mut e = EnvInfo { processes: process_count, ..Default::default() };
    unsafe {
        let mut v: OSVERSIONINFOW = std::mem::zeroed();
        v.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        RtlGetVersion(&mut v);
        let ubr = reg_dword(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "UBR");
        let display = reg_string(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "DisplayVersion").unwrap_or_default();
        e.os_build = match ubr {
            Some(u) => format!("{}.{}.{}.{} {}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber, u, display),
            None => format!("{}.{}.{} {}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber, display),
        }
        .trim()
        .to_string();
        e.cpu = reg_string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
            .unwrap_or_else(|| "不明".into());
        e.logical_cores = GetActiveProcessorCount(0xFFFF);
        e.uptime_hours = GetTickCount64() as f64 / 3_600_000.0;
        let mut counts: (u32, u32) = (0, 0);
        EnumWindows(Some(count_window), (&raw mut counts) as LPARAM);
        e.top_level_windows = counts.0;
        e.visible_top_level_windows = counts.1;
        let mut speed: u32 = 0;
        SystemParametersInfoW(SPI_GETMOUSESPEED, 0, (&raw mut speed).cast(), 0);
        e.mouse_speed = speed;
        let mut accel = [0i32; 3];
        SystemParametersInfoW(SPI_GETMOUSE, 0, accel.as_mut_ptr().cast(), 0);
        e.mouse_accel = accel[2] != 0;
        let mut kl = [0u16; 16];
        GetKeyboardLayoutNameW(kl.as_mut_ptr());
        let n = kl.iter().position(|&c| c == 0).unwrap_or(kl.len());
        e.keyboard_layout = String::from_utf16_lossy(&kl[..n]);
        let mut st: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut st);
        e.local_time = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        );
        e.file_stamp = format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        );
    }
    e
}
