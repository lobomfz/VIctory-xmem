//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first constrains it (its
//! constrained-change routines run), then suspends it (its suspend routines
//! run, and it has a second to save) and then ends the process. Closing the
//! title's window does the same here; a new launch then starts `victory`
//! again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi as gdi;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use crate::{HleModule, hle_export};

/// A suspend routine (`quiesced`) or a constrained-change routine
/// (`constrained`): both take a flag and the title's context.
type Routine = extern "system" fn(flag: u8, context: *mut c_void);

/// Registration id, routine and context.
type Registration = (usize, Routine, usize);

/// Each suspend routine.
static ROUTINES: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// Each constrained-change routine.
static CONSTRAINED: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

fn routines() -> MutexGuard<'static, Vec<Registration>> {
    ROUTINES.lock().unwrap_or_else(|e| e.into_inner())
}

fn constrained() -> MutexGuard<'static, Vec<Registration>> {
    CONSTRAINED.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

/// Adds `routine` to `list` and writes its registration id.
fn register(
    mut list: MutexGuard<'static, Vec<Registration>>,
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    let Some(routine) = routine else {
        return ERROR_INVALID_PARAMETER;
    };
    if registration.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    list.push((id, routine, context as usize));
    // SAFETY: checked non-null; the title passes room for its registration.
    unsafe { registration.write(id) };
    0
}

pub(crate) extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(routines(), routine, context, registration)
}

pub(crate) extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    routines().retain(|&(id, ..)| id != registration);
}

/// The host's own version never calls the routine (a desktop app is never
/// constrained), so a title waiting for it would never suspend.
pub(crate) extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(constrained(), routine, context, registration)
}

pub(crate) extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    constrained().retain(|&(id, ..)| id != registration);
}

/// The window procedure a title window had before ours.
const TITLE_PROC: PCWSTR = w!("victory.wndproc");

pub(crate) extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    let title = if parent.is_null() {
        w!("VIctory")
    } else {
        name
    };
    let defer_show = parent.is_null() && (style & wm::WS_VISIBLE) != 0;
    let create_style = if defer_show {
        style & !wm::WS_VISIBLE
    } else {
        style
    };
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style,
            class,
            title,
            create_style,
            x,
            y,
            width,
            height,
            parent,
            menu,
            instance,
            param,
        )
    };
    hook(hwnd);
    if defer_show && !hwnd.is_null() {
        // SAFETY: window was just created and hooked with a black background.
        unsafe { wm::ShowWindow(hwnd, wm::SW_SHOW) };
    }
    hwnd
}

/// See [`CreateWindowExW`].
pub(crate) extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    let title = if parent.is_null() {
        c"VIctory".as_ptr().cast()
    } else {
        name
    };
    let defer_show = parent.is_null() && (style & wm::WS_VISIBLE) != 0;
    let create_style = if defer_show {
        style & !wm::WS_VISIBLE
    } else {
        style
    };
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style,
            class,
            title,
            create_style,
            x,
            y,
            width,
            height,
            parent,
            menu,
            instance,
            param,
        )
    };
    hook(hwnd);
    if defer_show && !hwnd.is_null() {
        // SAFETY: window was just created and hooked with a black background.
        unsafe { wm::ShowWindow(hwnd, wm::SW_SHOW) };
    }
    hwnd
}

/// Display bounds for an enumerated host monitor.
#[derive(Clone, Copy)]
struct MonitorBounds {
    monitor: RECT,
    work: RECT,
    primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorTarget {
    Primary,
    Index(usize),
}

/// Reads `VICTORY_FULLSCREEN_MONITOR` (or `VICTORY_MONITOR` as fallback).
fn monitor_spec() -> Option<String> {
    std::env::var("VICTORY_FULLSCREEN_MONITOR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("VICTORY_MONITOR")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
}

fn parse_monitor_target(spec: Option<&str>) -> MonitorTarget {
    let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return MonitorTarget::Primary;
    };
    if raw.eq_ignore_ascii_case("primary") {
        return MonitorTarget::Primary;
    }
    if let Ok(index) = raw.parse::<usize>() {
        return MonitorTarget::Index(index);
    }
    tracing::warn!(
        spec = raw,
        "ignoring invalid VICTORY_FULLSCREEN_MONITOR / VICTORY_MONITOR; expected 'primary' or 0-based index"
    );
    MonitorTarget::Primary
}

fn select_monitor(
    monitors: &[MonitorBounds],
    spec: Option<&str>,
) -> Option<(usize, MonitorBounds)> {
    if monitors.is_empty() {
        return None;
    }
    let primary = || {
        monitors
            .iter()
            .copied()
            .enumerate()
            .find(|(_, m)| m.primary)
            .unwrap_or((0, monitors[0]))
    };
    match parse_monitor_target(spec) {
        MonitorTarget::Primary => Some(primary()),
        MonitorTarget::Index(index) => {
            if let Some(&mon) = monitors.get(index) {
                Some((index, mon))
            } else {
                tracing::warn!(
                    index,
                    count = monitors.len(),
                    "requested monitor index out of range; falling back to primary"
                );
                Some(primary())
            }
        }
    }
}

fn enumerate_monitors() -> Vec<MonitorBounds> {
    extern "system" fn collect(
        hmon: gdi::HMONITOR,
        _hdc: gdi::HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> windows_sys::core::BOOL {
        // SAFETY: `lparam` points to `Vec<MonitorBounds>` for the duration of `EnumDisplayMonitors`.
        let list = unsafe { &mut *(lparam as *mut Vec<MonitorBounds>) };
        let mut info = gdi::MONITORINFO {
            cbSize: std::mem::size_of::<gdi::MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: valid `hmon` from `EnumDisplayMonitors` and initialized `MONITORINFO`.
        if unsafe { gdi::GetMonitorInfoW(hmon, &mut info) } != 0 {
            list.push(MonitorBounds {
                monitor: info.rcMonitor,
                work: info.rcWork,
                primary: (info.dwFlags & wm::MONITORINFOF_PRIMARY) != 0,
            });
        }
        1
    }

    let mut monitors = Vec::new();
    // SAFETY: `collect` only appends to `monitors`, which outlives the synchronous enumeration.
    unsafe {
        gdi::EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            (&raw mut monitors) as isize,
        );
    }
    monitors
}

fn log_monitors_once(monitors: &[MonitorBounds]) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        for (index, m) in monitors.iter().enumerate() {
            tracing::info!(
                index = %format_args!("{index} (0-based)"),
                primary = m.primary,
                x = m.monitor.left,
                y = m.monitor.top,
                width = m.monitor.right - m.monitor.left,
                height = m.monitor.bottom - m.monitor.top,
                work_x = m.work.left,
                work_y = m.work.top,
                work_width = m.work.right - m.work.left,
                work_height = m.work.bottom - m.work.top,
                "detected display monitor (0-based index; set VICTORY_FULLSCREEN_MONITOR=<index> or 'primary')"
            );
        }
    });
}

fn fit_rect(
    has_parent: bool,
    area: Option<&RECT>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    limit: Option<(i32, i32)>,
    has_monitor_spec: bool,
) -> (i32, i32, i32, i32) {
    let Some(area) = area else {
        return (x, y, width, height);
    };
    if has_parent || width <= 0 || height <= 0 || area.right <= area.left || area.bottom <= area.top
    {
        return (x, y, width, height);
    }
    let fitted = fit_with_limit(area, width, height, limit);
    let (w, h) = fitted;
    if w <= 0 || h <= 0 || (fitted == (width, height) && !has_monitor_spec) {
        return (x, y, width, height);
    }
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the target monitor's work area is shrunk to
/// fit, keeping its proportions, and centred on that monitor
/// (`VICTORY_FULLSCREEN_MONITOR` / `VICTORY_MONITOR`, default primary); what
/// it shows is scaled to it (the swap chain stretches).
/// `VICTORY_WINDOW_MAX=WIDTHxHEIGHT` applies a smaller limit without changing
/// the title's render targets.
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let spec = monitor_spec();
    let monitors = enumerate_monitors();
    let mut area = RECT::default();
    let known = if let Some((_, mon)) = select_monitor(&monitors, spec.as_deref()) {
        area = mon.work;
        true
    } else {
        // SAFETY: `area` receives the primary monitor's work area.
        unsafe {
            wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) != 0
        }
    };
    let limit = window_limit();
    let (left, top, w, h) = fit_rect(
        !parent.is_null(),
        known.then_some(&area),
        x,
        y,
        width,
        height,
        limit,
        spec.is_some(),
    );
    if (w, h) != (width, height) {
        tracing::info!(
            width,
            height,
            to = ?(w, h),
            ?limit,
            "title window fitted to the screen"
        );
    }
    (left, top, w, h)
}

fn parse_window_limit(value: &str) -> Option<(i32, i32)> {
    let (width, height) = value.trim().split_once(['x', 'X'])?;
    let (width, height) = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn window_limit() -> Option<(i32, i32)> {
    static LIMIT: std::sync::OnceLock<Option<(i32, i32)>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let value = std::env::var_os("VICTORY_WINDOW_MAX")?;
        let parsed = value.to_str().and_then(parse_window_limit);
        if parsed.is_none() {
            tracing::warn!(
                ?value,
                "ignoring invalid VICTORY_WINDOW_MAX; expected positive WIDTHxHEIGHT"
            );
        }
        parsed
    })
}

fn fit_with_limit(area: &RECT, width: i32, height: i32, limit: Option<(i32, i32)>) -> (i32, i32) {
    let Some((max_width, max_height)) = limit else {
        return fit_into(area, width, height);
    };
    let bounded = RECT {
        left: 0,
        top: 0,
        right: (area.right - area.left).min(max_width),
        bottom: (area.bottom - area.top).min(max_height),
    };
    fit_into(&bounded, width, height)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    // SAFETY: a window this thread just created. The title's procedure is
    // stored before ours can run.
    unsafe {
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
        let black = gdi::GetStockObject(gdi::BLACK_BRUSH);
        wm::SetClassLongPtrW(hwnd, wm::GCLP_HBRBACKGROUND, black as isize);
        if wm::GetParent(hwnd).is_null() {
            fullscreen(hwnd);
        }
    }
    super::gameinput::mouse::install(hwnd);
}

/// `VICTORY_FULLSCREEN=1` makes the title's window borderless and covers the
/// target monitor (`VICTORY_FULLSCREEN_MONITOR` / `VICTORY_MONITOR`: "primary"
/// by default, or 0-based index from monitor enumeration;
/// `VICTORY_FULLSCREEN_RES=WIDTHxHEIGHT` for another size). Wine hands a
/// borderless window that covers the monitor to the window manager as full screen.
/// The frame is drawn into it at its own proportions, with black bars on a screen
/// of another shape if `VICTORY_PILLARBOX=1` (victory-gpu's `pillarbox`).
fn fullscreen(hwnd: HWND) {
    if std::env::var_os("VICTORY_FULLSCREEN").is_none_or(|v| v != "1") {
        return;
    }
    let monitors = enumerate_monitors();
    log_monitors_once(&monitors);
    let spec = monitor_spec();
    // SAFETY: a top-level window this thread just created.
    unsafe {
        let (monitor_index, primary, mon_x, mon_y, mon_w, mon_h) =
            if let Some((index, mon)) = select_monitor(&monitors, spec.as_deref()) {
                (
                    Some(index),
                    mon.primary,
                    mon.monitor.left,
                    mon.monitor.top,
                    mon.monitor.right - mon.monitor.left,
                    mon.monitor.bottom - mon.monitor.top,
                )
            } else {
                let hmon = gdi::MonitorFromWindow(hwnd, gdi::MONITOR_DEFAULTTOPRIMARY);
                let mut info = gdi::MONITORINFO {
                    cbSize: std::mem::size_of::<gdi::MONITORINFO>() as u32,
                    ..Default::default()
                };
                if !hmon.is_null() && gdi::GetMonitorInfoW(hmon, &mut info) != 0 {
                    (
                        None,
                        (info.dwFlags & wm::MONITORINFOF_PRIMARY) != 0,
                        info.rcMonitor.left,
                        info.rcMonitor.top,
                        info.rcMonitor.right - info.rcMonitor.left,
                        info.rcMonitor.bottom - info.rcMonitor.top,
                    )
                } else {
                    (
                        None,
                        true,
                        0,
                        0,
                        wm::GetSystemMetrics(wm::SM_CXSCREEN),
                        wm::GetSystemMetrics(wm::SM_CYSCREEN),
                    )
                }
            };
        let (width, height) = std::env::var("VICTORY_FULLSCREEN_RES")
            .ok()
            .as_deref()
            .and_then(parse_window_limit)
            .unwrap_or_else(|| {
                if mon_w > 0 && mon_h > 0 {
                    (mon_w, mon_h)
                } else {
                    (
                        wm::GetSystemMetrics(wm::SM_CXSCREEN),
                        wm::GetSystemMetrics(wm::SM_CYSCREEN),
                    )
                }
            });
        let style = wm::GetWindowLongW(hwnd, wm::GWL_STYLE) as u32;
        let ex = wm::GetWindowLongW(hwnd, wm::GWL_EXSTYLE) as u32;
        let frame = wm::WS_EX_CLIENTEDGE
            | wm::WS_EX_WINDOWEDGE
            | wm::WS_EX_DLGMODALFRAME
            | wm::WS_EX_STATICEDGE;
        wm::SetWindowLongW(
            hwnd,
            wm::GWL_STYLE,
            ((style & !wm::WS_OVERLAPPEDWINDOW) | wm::WS_POPUP) as i32,
        );
        wm::SetWindowLongW(hwnd, wm::GWL_EXSTYLE, (ex & !frame) as i32);
        wm::SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            mon_x,
            mon_y,
            width,
            height,
            wm::SWP_FRAMECHANGED | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
        );
        tracing::info!(
            monitor_index,
            primary,
            x = mon_x,
            y = mon_y,
            width,
            height,
            "title window made borderless full screen"
        );
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(result) = super::gameinput::mouse::window_message(hwnd, message, wparam, lparam) {
        return result;
    }
    if message == wm::WM_ERASEBKGND {
        let mut rect = RECT::default();
        // SAFETY: `hwnd` is a valid window and `wparam` is the erase HDC.
        unsafe {
            if wm::GetClientRect(hwnd, &mut rect) != 0 {
                let black = gdi::GetStockObject(gdi::BLACK_BRUSH) as gdi::HBRUSH;
                gdi::FillRect(wparam as gdi::HDC, &rect, black);
            }
        }
        return 1;
    }
    // A user close (close button, Alt+F4, window or taskbar menu); a
    // console title never sees one, nor a WM_CLOSE from it.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize {
        end_title("window closed", Box::new(|| {}));
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    if message == wm::WM_SETCURSOR
        && (lparam as u32 & 0xFFFF) == wm::HTCLIENT
        && super::gameinput::cursor_locked()
    {
        // SAFETY: hides the cursor only inside our client area on the UI thread.
        unsafe { wm::SetCursor(std::ptr::null_mut()) };
        return 1;
    }
    // SAFETY: the procedure `hook` stored, called the way the system would.
    unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            wm::RemovePropW(hwnd, TITLE_PROC);
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        wm::CallWindowProcW(title, hwnd, message, wparam, lparam)
    }
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let constrain = constrained().clone();
    let suspend = routines().clone();
    tracing::info!(
        constrained = constrain.len(),
        routines = suspend.len(),
        "{why}: suspending the title"
    );
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("{how}; ending the title");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        constrain_then_suspend(&constrain, &suspend);
        finish("title suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("title did not finish suspending in time");
    });
}

/// Runs the constrained-change routines (constrained), then the suspend
/// routines (quiesced), as the console does when it suspends a title.
/// Grand Theft Auto VI's suspend routine waits for a state that only its
/// constrained routine brings about; called alone it never returns.
fn constrain_then_suspend(constrain: &[Registration], suspend: &[Registration]) {
    for &(_, routine, context) in constrain.iter().chain(suspend) {
        routine(1, context as *mut c_void);
    }
}

/// Set in the environment of a relaunched `victory`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "VICTORY_RELAUNCHED_FROM";

/// Starts `victory` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunched"),
        Err(e) => tracing::warn!(%e, "relaunch failed; the title just ends"),
    }
}

/// In a relaunched `victory`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us.
    unsafe {
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    // Compiled host pipelines kept for the next run.
    #[cfg(windows)]
    victory_gpu::pipeline::save_pipeline_cache();
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn noop(_: u8, _: *mut c_void) {}

    #[test]
    fn registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        UnregisterAppStateChangeNotification(a);
        let left: Vec<_> = routines().iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    #[test]
    fn constrained_registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(None, std::ptr::null_mut(), &mut a),
            ERROR_INVALID_PARAMETER
        );
        UnregisterAppConstrainedChangeNotification(a);
        let left: Vec<_> = constrained().iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    /// What `recording_routine` saw: (context, flag) per call, in order.
    static CALLS: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());

    extern "system" fn recording_routine(flag: u8, context: *mut c_void) {
        CALLS.lock().unwrap().push((context as usize, flag));
    }

    #[test]
    fn constrained_routines_run_before_suspend_routines() {
        let r: Routine = recording_routine;
        constrain_then_suspend(&[(1, r, 10), (2, r, 11)], &[(3, r, 20), (4, r, 21)]);
        assert_eq!(*CALLS.lock().unwrap(), [(10, 1), (11, 1), (20, 1), (21, 1)]);
    }

    #[test]
    fn oversized_windows_shrink_to_the_screen() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_into(&area, 3840, 2160), (1848, 1040));
        assert_eq!(fit_into(&area, 1280, 720), (1280, 720));
        assert_eq!(
            fit_into(&area, wm::CW_USEDEFAULT, 0),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_fits_4k_into_1080p() {
        let area = RECT {
            left: 100,
            top: 50,
            right: 2660,
            bottom: 1490,
        };
        assert_eq!(
            fit_with_limit(&area, 3840, 2160, Some((1920, 1080))),
            (1920, 1080)
        );
        assert_eq!(
            fit_with_limit(&area, 640, 480, Some((1920, 1080))),
            (640, 480)
        );
        assert_eq!(fit_with_limit(&area, 3840, 2160, None), (2560, 1440));
    }

    #[test]
    fn configured_window_limit_still_respects_the_work_area() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(
            fit_with_limit(&area, 3840, 2160, Some((2560, 1440))),
            (1848, 1040)
        );
        assert_eq!(
            fit_with_limit(&area, wm::CW_USEDEFAULT, 0, Some((1920, 1080))),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_preserves_non_widescreen_proportions() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        assert_eq!(
            fit_with_limit(&area, 1600, 1200, Some((1920, 1080))),
            (1440, 1080)
        );
    }

    #[test]
    fn window_limit_requires_two_positive_dimensions() {
        assert_eq!(parse_window_limit("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_window_limit(" 1920 X 1080 "), Some((1920, 1080)));
        for bad in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "-1x1080",
            "1920x-1",
            "1920x1080x2",
            "2147483648x1080",
        ] {
            assert_eq!(parse_window_limit(bad), None, "{bad}");
        }
    }

    #[test]
    fn hooked_windows_still_reach_the_title_procedure() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("before"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        let mut text = [0u16; 16];
        // SAFETY: our window; the buffer holds 16 characters.
        unsafe {
            wm::SetWindowTextW(hwnd, w!("after"));
            let n = wm::GetWindowTextW(hwnd, text.as_mut_ptr(), 16);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), "after");
            assert!(!wm::GetPropW(hwnd, TITLE_PROC).is_null());
            wm::DestroyWindow(hwnd);
        }
    }

    thread_local! {
        /// The system commands `recording` received, low four bits cleared.
        static COMMANDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Stands in for a title's procedure: notes system commands and acts
    /// on none of them (no menu loop, no minimising).
    extern "system" fn recording(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == wm::WM_SYSCOMMAND {
            COMMANDS.with(|c| c.borrow_mut().push(wparam & 0xFFF0));
            return 0;
        }
        // SAFETY: the system's default procedure, called as the system would.
        unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn the_keyboard_menu_never_reaches_the_title() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("menu"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        // SAFETY: our window, owned by this thread, so each message is
        // handled before SendMessageW returns. `recording` stands in for the
        // title's procedure and the original is put back before the window
        // is destroyed.
        unsafe {
            let title = wm::GetPropW(hwnd, TITLE_PROC);
            wm::SetPropW(hwnd, TITLE_PROC, recording as *const () as *mut c_void);
            let command = |c: u32, key: u8| {
                wm::SendMessageW(hwnd, wm::WM_SYSCOMMAND, c as usize, LPARAM::from(key))
            };
            command(wm::SC_KEYMENU, 0); // Alt or F10
            command(wm::SC_KEYMENU, b' '); // Alt+Space
            command(wm::SC_KEYMENU | 1, 0); // the low bits are the system's
            command(wm::SC_MINIMIZE, 0);
            wm::SetPropW(hwnd, TITLE_PROC, title);
            wm::DestroyWindow(hwnd);
        }
        let seen = COMMANDS.with(|c| c.borrow().clone());
        assert_eq!(seen, [wm::SC_MINIMIZE as usize]);
    }

    #[test]
    fn monitor_selection_picks_primary_or_requested_index() {
        let monitors = [
            // Secondary monitor at (0, 0), like DP-2 in a left-of-primary layout.
            MonitorBounds {
                monitor: RECT {
                    left: 0,
                    top: 0,
                    right: 2560,
                    bottom: 1440,
                },
                work: RECT {
                    left: 0,
                    top: 0,
                    right: 2560,
                    bottom: 1400,
                },
                primary: false,
            },
            // Primary HDR monitor at (2560, 0), like DP-1.
            MonitorBounds {
                monitor: RECT {
                    left: 2560,
                    top: 0,
                    right: 5120,
                    bottom: 1440,
                },
                work: RECT {
                    left: 2560,
                    top: 0,
                    right: 5120,
                    bottom: 1400,
                },
                primary: true,
            },
        ];

        assert_eq!(parse_monitor_target(None), MonitorTarget::Primary);
        assert_eq!(parse_monitor_target(Some("")), MonitorTarget::Primary);
        assert_eq!(
            parse_monitor_target(Some(" Primary ")),
            MonitorTarget::Primary
        );
        assert_eq!(parse_monitor_target(Some("1")), MonitorTarget::Index(1));
        assert_eq!(parse_monitor_target(Some(" 0 ")), MonitorTarget::Index(0));
        assert_eq!(parse_monitor_target(Some("bogus")), MonitorTarget::Primary);

        // Default / "primary" selects index 1 (DP-1 at x=2560).
        let (idx, mon) = select_monitor(&monitors, None).unwrap();
        assert_eq!((idx, mon.monitor.left, mon.monitor.top, mon.primary), (1, 2560, 0, true));

        let (idx, mon) = select_monitor(&monitors, Some("primary")).unwrap();
        assert_eq!((idx, mon.monitor.left, mon.monitor.top, mon.primary), (1, 2560, 0, true));

        // Explicit index 0 picks the monitor at (0, 0).
        let (idx, mon) = select_monitor(&monitors, Some("0")).unwrap();
        assert_eq!((idx, mon.monitor.left, mon.monitor.top, mon.primary), (0, 0, 0, false));

        // Out-of-range index falls back to primary.
        let (idx, mon) = select_monitor(&monitors, Some("9")).unwrap();
        assert_eq!((idx, mon.monitor.left, mon.monitor.top, mon.primary), (1, 2560, 0, true));

        // If no monitor is marked primary, falls back to index 0.
        let no_primary = [MonitorBounds {
            primary: false,
            ..monitors[0]
        }];
        let (idx, mon) = select_monitor(&no_primary, None).unwrap();
        assert_eq!((idx, mon.monitor.left), (0, 0));

        assert!(select_monitor(&[], None).is_none());
    }

    #[test]
    fn fit_rect_ignores_non_positive_dimensions_even_with_monitor_spec() {
        let monitors = [
            MonitorBounds {
                monitor: RECT {
                    left: 0,
                    top: 0,
                    right: 2560,
                    bottom: 1440,
                },
                work: RECT {
                    left: 0,
                    top: 0,
                    right: 2560,
                    bottom: 1400,
                },
                primary: false,
            },
            MonitorBounds {
                monitor: RECT {
                    left: 2560,
                    top: 0,
                    right: 5120,
                    bottom: 1440,
                },
                work: RECT {
                    left: 2560,
                    top: 0,
                    right: 5120,
                    bottom: 1400,
                },
                primary: true,
            },
        ];

        for spec in [Some("0"), Some("primary")] {
            let (_, mon) = select_monitor(&monitors, spec).unwrap();
            assert_eq!(
                fit_rect(
                    false,
                    Some(&mon.work),
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                    None,
                    true,
                ),
                (
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                )
            );
            assert_eq!(
                fit_rect(false, Some(&mon.work), 12, 34, 0, 0, None, true),
                (12, 34, 0, 0)
            );
            assert_eq!(
                fit_rect(false, Some(&mon.work), 12, 34, -100, 720, None, true),
                (12, 34, -100, 720)
            );
        }

        // Positive fitting window is centered on the selected target monitor when spec is set.
        let (_, primary) = select_monitor(&monitors, Some("primary")).unwrap();
        assert_eq!(
            fit_rect(false, Some(&primary.work), 0, 0, 1920, 1080, None, true),
            (2880, 160, 1920, 1080)
        );
        // Without a monitor spec and without shrinking, position is left untouched.
        assert_eq!(
            fit_rect(false, Some(&primary.work), 50, 60, 1920, 1080, None, false),
            (50, 60, 1920, 1080)
        );
        // Child windows and unknown work areas are never repositioned or resized.
        assert_eq!(
            fit_rect(true, Some(&primary.work), 50, 60, 3840, 2160, None, true),
            (50, 60, 3840, 2160)
        );
        assert_eq!(
            fit_rect(false, None, 50, 60, 3840, 2160, None, true),
            (50, 60, 3840, 2160)
        );
    }
}
