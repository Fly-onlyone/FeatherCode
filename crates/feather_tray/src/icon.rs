//! The icon in the notification area. This process lives as long as the user is signed in, so it
//! uses only Win32 and starts other processes for everything else.

use std::{
    cell::{Cell, RefCell},
    os::windows::io::AsRawHandle as _,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail, ensure};
use feather_background::BackgroundRequest;
use semver::Version;
use util::{ResultExt as _, command::new_std_command};
use windows::{
    Win32::{
        Foundation::{
            FILETIME, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
        },
        System::{
            LibraryLoader::{
                GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            },
            Threading::{GetProcessTimes, WaitForSingleObject},
        },
        UI::{
            HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi},
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO,
                NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
                NIN_BALLOONUSERCLICK, NIN_SELECT, NINF_KEY, NOTIFY_ICON_DATA_FLAGS,
                NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
                Shell_NotifyIconGetRect, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
                DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA,
                GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, HICON,
                HMENU, IMAGE_ICON, KillTimer, LR_DEFAULTCOLOR, LoadImageW, MF_SEPARATOR, MF_STRING,
                MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
                SM_CXSMICON, SM_CYSMICON, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
                TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
                WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_DISPLAYCHANGE,
                WM_DPICHANGED, WM_NULL, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
            },
        },
    },
    core::{HSTRING, PCSTR, PCWSTR, w},
};

use crate::{
    ICON_MUTEX, install,
    installation::{self, CloseStep, CloseWait, Installation},
    popup::Page,
    processes::{self, SingleInstance, allow_foreground},
    releases::CHECK_INTERVAL,
    tray_settings::{LoginStart, TraySettings},
};

pub const ICON_WINDOW_CLASS: &str = "FeatherCode.Tray.Icon";

const TOOLTIP: &str = "Feather";
/// The resource number that `crates/windows_resources` gives the icon.
const ICON_RESOURCE: usize = 1;
const ICON_ID: u32 = 1;

/// `NIN_SELECT` from the keyboard. The `windows` crate has no constant for it.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

const WM_ICON_EVENT: u32 = WM_APP + 1;
/// Sent by a second start of this program.
const WM_SHOW_POPUP: u32 = WM_APP + 2;
const WM_CHECK_FINISHED: u32 = WM_APP + 3;

const CHECK_TIMER: usize = 1;
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
const ADD_TIMER: usize = 2;
const ADD_INTERVAL: Duration = Duration::from_secs(5);
const EXIT_TIMER: usize = 3;
const EXIT_INTERVAL: Duration = Duration::from_millis(500);
/// As above, while agents finish, which can take hours.
const EXIT_AGENTS_INTERVAL: Duration = Duration::from_secs(3);

const MENU_OPEN: usize = 1;
const MENU_SETTINGS: usize = 2;
const MENU_EXIT: usize = 3;

const POPUP_CLOSE_LIMIT: Duration = Duration::from_millis(400);
const POPUP_CLOSED_BY_CLICK: Duration = Duration::from_millis(500);
const FIRST_INSTANCE_LIMIT: Duration = Duration::from_secs(5);
const FIRST_INSTANCE_INTERVAL: Duration = Duration::from_millis(100);

/// Who starts the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconStart {
    /// Windows at the sign-in, the installer, or the user with the program itself.
    Direct,
    /// The IDE, each time it has started.
    WithIde,
    /// The user, with the command of the IDE that shows the icon.
    ByCommand,
}

/// What the start of the icon depends on.
#[derive(Clone, Copy, Debug, Default)]
struct IconSituation {
    is_running: bool,
    /// The option "Start with Windows".
    starts_with_windows: bool,
    /// Only a user starts a shortcut, for example one in the taskbar.
    from_shortcut: bool,
    /// The installer has ended the icon, replaces its program, and starts it again.
    setup_is_running: bool,
    /// The icon would stay when Feather ends, and start it as administrator from then on.
    is_administrator: bool,
}

impl IconSituation {
    fn now(is_running: bool) -> Self {
        Self {
            is_running,
            starts_with_windows: LoginStart::new().is_on(),
            from_shortcut: processes::is_started_by_shortcut(),
            setup_is_running: SingleInstance::is_held(&setup_mutex()),
            is_administrator: processes::runs_as_administrator()
                .context("failed to find out whether this is an administrator")
                .log_err()
                .unwrap_or(false),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum IconStep {
    ShowIcon,
    OpenPopup,
    Nothing,
    Refuse(&'static str),
}

impl IconStart {
    fn step(self, situation: IconSituation) -> IconStep {
        let obstacle = if situation.setup_is_running {
            Some("Feather is being installed")
        } else if situation.is_administrator {
            Some("Feather runs as administrator")
        } else {
            None
        };
        match self {
            // Windows starts its programs some time after the sign-in. Feather can be open by then
            // and have brought the icon, and a popup would take the focus from it.
            Self::Direct if situation.is_running && situation.from_shortcut => IconStep::OpenPopup,
            _ if situation.is_running => IconStep::Nothing,
            Self::Direct => IconStep::ShowIcon,
            Self::WithIde if !situation.starts_with_windows || obstacle.is_some() => {
                IconStep::Nothing
            }
            Self::WithIde => IconStep::ShowIcon,
            Self::ByCommand => obstacle.map_or(IconStep::ShowIcon, IconStep::Refuse),
        }
    }
}

/// `SetupMutex` in `crates/zed/resources/windows/zed.iss`.
fn setup_mutex() -> String {
    format!("{}-Instance-MutexSetup", release_channel::app_identifier())
}

pub fn run(start: IconStart) -> Result<()> {
    let instance = SingleInstance::acquire(ICON_MUTEX)?;
    match start.step(IconSituation::now(instance.is_none())) {
        IconStep::ShowIcon => {}
        IconStep::OpenPopup => return show_popup_of_first_instance(),
        IconStep::Nothing => return Ok(()),
        IconStep::Refuse(reason) => bail!("the icon is not shown: {reason}"),
    }
    let class_name = HSTRING::from(ICON_WINDOW_CLASS);
    // SAFETY: asks for the module of this process, which is never unloaded.
    let instance = HINSTANCE::from(unsafe { GetModuleHandleW(None) }?);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_procedure),
        hInstance: instance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `class` and the name it points to live through the call, which copies them.
    let atom = unsafe { RegisterClassW(&class) };
    ensure!(
        atom != 0,
        "failed to register the window class: {}",
        std::io::Error::last_os_error()
    );
    // A message-only window would not get the broadcast that the taskbar was created again.
    // SAFETY: the class is registered, and the strings outlive the call.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            &class_name,
            w!("Feather"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .context("failed to create the window of the icon")?;

    let tray = TrayIcon::new(window, instance)?;
    // SAFETY: `window_procedure` reads the pointer until the window is destroyed. That happens
    // inside the message loop below, and `tray` lives until after it.
    unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, &raw const tray as isize) };
    tray.add_or_retry();
    tray.set_timer(CHECK_TIMER, FIRST_CHECK_DELAY);
    install::remove_leftovers().log_err();
    Installation::of_this_program()
        .and_then(|installation| installation.repair_interrupted_update())
        .log_err();
    run_message_loop()
}

fn run_message_loop() -> Result<()> {
    let mut message = MSG::default();
    loop {
        // SAFETY: `message` is valid for writes.
        match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
            0 => return Ok(()),
            -1 => bail!(
                "failed to get a window message: {}",
                std::io::Error::last_os_error()
            ),
            _ => {
                // SAFETY: `message` was filled by the call above.
                unsafe { DispatchMessageW(&message) };
            }
        }
    }
}

fn show_popup_of_first_instance() -> Result<()> {
    let started = Instant::now();
    loop {
        // SAFETY: the class name lives until the end of the statement.
        let window = unsafe { FindWindowW(&HSTRING::from(ICON_WINDOW_CLASS), PCWSTR::null()) };
        if let Ok(window) = window {
            let mut process_id = 0;
            // SAFETY: the pointer is valid for the call.
            unsafe { GetWindowThreadProcessId(window, Some(&raw mut process_id)) };
            allow_foreground(process_id);
            // SAFETY: the message carries no pointers.
            return unsafe { PostMessageW(Some(window), WM_SHOW_POPUP, WPARAM(0), LPARAM(0)) }
                .context("failed to reach the running tray application");
        }
        ensure!(
            started.elapsed() < FIRST_INSTANCE_LIMIT,
            "the running tray application has no window"
        );
        thread::sleep(FIRST_INSTANCE_INTERVAL);
    }
}

/// `window_procedure` can run again while one of the methods is on the stack, for example while
/// the menu is open. So no `RefCell` may stay borrowed across a call that handles messages.
struct TrayIcon {
    window: HWND,
    instance: HINSTANCE,
    program: PathBuf,
    /// The message that the taskbar broadcasts when it starts, also after a crash.
    taskbar_created: u32,
    icon: Cell<HICON>,
    icon_dpi: Cell<u32>,
    popup: RefCell<Option<Child>>,
    is_checking: Cell<bool>,
    /// Set while the icon waits for Feather to close, to go after it.
    closing: RefCell<Option<CloseWait>>,
    check_sender: mpsc::Sender<Result<Option<Version>>>,
    check_receiver: mpsc::Receiver<Result<Option<Version>>>,
}

impl TrayIcon {
    fn new(window: HWND, instance: HINSTANCE) -> Result<Self> {
        let (check_sender, check_receiver) = mpsc::channel();
        let icon_dpi = taskbar_dpi();
        Ok(Self {
            window,
            instance,
            program: std::env::current_exe()?,
            // SAFETY: the name is a static NUL-terminated string.
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            icon: Cell::new(load_icon(instance, icon_dpi)?),
            icon_dpi: Cell::new(icon_dpi),
            popup: RefCell::new(None),
            is_checking: Cell::new(false),
            closing: RefCell::new(None),
            check_sender,
            check_receiver,
        })
    }

    /// Returns `None` for a message that Windows should handle.
    fn handle_message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_ICON_EVENT => {
                // The high word is the number of the icon.
                match lparam.0 as u32 & 0xFFFF {
                    NIN_SELECT | NIN_KEYSELECT => self.toggle_popup(),
                    NIN_BALLOONUSERCLICK => self.open_popup(Page::Tools),
                    WM_CONTEXTMENU => {
                        self.show_menu().log_err();
                    }
                    _ => {}
                }
            }
            WM_SHOW_POPUP => self.open_popup(Page::Tools),
            WM_CHECK_FINISHED => self.finish_checks(),
            WM_TIMER if wparam.0 == CHECK_TIMER => {
                self.set_timer(CHECK_TIMER, CHECK_INTERVAL);
                self.start_check();
                install::remove_leftovers().log_err();
            }
            WM_TIMER if wparam.0 == ADD_TIMER => {
                self.stop_timer(ADD_TIMER);
                self.add_or_retry();
            }
            WM_TIMER if wparam.0 == EXIT_TIMER => {
                if let Err(error) = self.follow_exit() {
                    log::error!("failed to see whether Feather has closed: {error:#}");
                    self.stay();
                }
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
                self.update_icon_size().log_err();
                return None;
            }
            WM_CLOSE => {
                self.remove().log_err();
            }
            WM_DESTROY => {
                self.notify_shell(NIM_DELETE, &self.icon_data(NOTIFY_ICON_DATA_FLAGS(0)))
                    .log_err();
                // SAFETY: ends the message loop of this thread.
                unsafe { PostQuitMessage(0) };
            }
            _ if message == self.taskbar_created => {
                // The taskbar also sends this when only its DPI has changed.
                self.update_icon_size().log_err();
                self.add_or_retry();
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn icon_data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: ICON_ID,
            uFlags: flags,
            ..Default::default()
        }
    }

    fn notify_shell(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> Result<()> {
        // SAFETY: `data` has its size set and lives through the call.
        let succeeded = unsafe { Shell_NotifyIconW(message, data) }.as_bool();
        ensure!(
            succeeded,
            "the taskbar refused the icon message {}",
            message.0
        );
        Ok(())
    }

    fn add(&self) -> Result<()> {
        let mut data = self.icon_data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        data.uCallbackMessage = WM_ICON_EVENT;
        data.hIcon = self.icon.get();
        copy_text(&mut data.szTip, TOOLTIP);
        if self.notify_shell(NIM_ADD, &data).is_err() {
            // The icon is still there when the taskbar was not started again.
            self.notify_shell(NIM_MODIFY, &data)?;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        self.notify_shell(NIM_SETVERSION, &data)
    }

    /// Right after the user signs in, the taskbar may be too busy to take the icon.
    fn add_or_retry(&self) {
        if let Err(error) = self.add() {
            log::info!("trying to add the icon again soon: {error:#}");
            self.set_timer(ADD_TIMER, ADD_INTERVAL);
        }
    }

    fn update_icon_size(&self) -> Result<()> {
        let dpi = taskbar_dpi();
        if dpi == self.icon_dpi.get() {
            return Ok(());
        }
        let icon = load_icon(self.instance, dpi)?;
        let old_icon = self.icon.replace(icon);
        self.icon_dpi.set(dpi);
        let mut data = self.icon_data(NIF_ICON);
        data.hIcon = icon;
        let result = self.notify_shell(NIM_MODIFY, &data);
        // SAFETY: the icon was loaded by `load_icon` without sharing, and the shell keeps a copy.
        unsafe { DestroyIcon(old_icon) }?;
        result
    }

    fn set_timer(&self, timer: usize, delay: Duration) {
        // SAFETY: the window belongs to this thread, and no callback is given.
        let result = unsafe { SetTimer(Some(self.window), timer, delay.as_millis() as u32, None) };
        if result == 0 {
            log::error!(
                "failed to start a timer: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    fn stop_timer(&self, timer: usize) {
        // SAFETY: the window belongs to this thread.
        unsafe { KillTimer(Some(self.window), timer) }.log_err();
    }

    /// A click on the icon takes the focus from an open popup, which closes it. That click is
    /// not meant to open it again.
    fn toggle_popup(&self) {
        let was_closed = self
            .popup
            .borrow_mut()
            .as_mut()
            .is_some_and(was_closed_by_this_click);
        if !was_closed {
            self.open_popup(Page::Tools);
        }
    }

    fn open_popup(&self, page: Page) {
        self.try_open_popup(page)
            .context("failed to open the popup")
            .log_err();
    }

    fn try_open_popup(&self, page: Page) -> Result<()> {
        let running_popup = match self.popup.borrow_mut().as_mut() {
            Some(popup) => popup.try_wait()?.is_none().then(|| popup.id()),
            None => None,
        };
        if let Some(process_id) = running_popup {
            // It stays open without the focus while it works on an update.
            processes::bring_popup_to_front(&[process_id])?;
            return Ok(());
        }

        let mut command = Command::new(&self.program);
        command.arg("--popup");
        if page == Page::Settings {
            command.arg("settings");
        }
        #[allow(
            clippy::disallowed_methods,
            reason = "this process has no executor that a slow start could block"
        )]
        let popup = command.spawn();
        let popup = popup?;
        allow_foreground(popup.id());
        *self.popup.borrow_mut() = Some(popup);
        Ok(())
    }

    /// Closes Feather, which asks about unsaved files and working agents, and then removes the
    /// icon. When the user cancels there, both stay.
    fn exit(&self) -> Result<()> {
        let ide_is_running = Installation::of_this_program()
            .and_then(|installation| installation.ide_process_ids())
            .context("failed to find out whether Feather is open")
            .log_err()
            .is_some_and(|process_ids| !process_ids.is_empty());
        if !ide_is_running {
            return self.remove();
        }
        Installation::of_this_program()?.send_to_ide(BackgroundRequest::Exit)?;
        self.closing.replace(Some(CloseWait::new(Instant::now())));
        self.set_timer(EXIT_TIMER, EXIT_INTERVAL);
        Ok(())
    }

    fn follow_exit(&self) -> Result<()> {
        let ide = Installation::of_this_program()?.ide_state()?;
        let step = match self.closing.borrow_mut().as_mut() {
            Some(closing) => closing.step(Instant::now(), &ide),
            None => CloseStep::StayedOpen,
        };
        match step {
            CloseStep::Closing => self.set_timer(EXIT_TIMER, EXIT_INTERVAL),
            CloseStep::WaitingForAgents(_) => self.set_timer(EXIT_TIMER, EXIT_AGENTS_INTERVAL),
            CloseStep::Closed => self.remove()?,
            CloseStep::StayedOpen => self.stay(),
        }
        Ok(())
    }

    fn stay(&self) {
        self.stop_timer(EXIT_TIMER);
        self.closing.replace(None);
    }

    fn remove(&self) -> Result<()> {
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(self.window) }.context("failed to remove the icon")
    }

    fn show_menu(&self) -> Result<()> {
        // SAFETY: takes nothing. The menu gets an owner that destroys it.
        let menu = Menu(unsafe { CreatePopupMenu() }?);
        for entry in MENU_ENTRIES {
            // SAFETY: the menu is open, and it copies the text, which outlives the call.
            unsafe {
                match entry {
                    Some((command, title)) => {
                        AppendMenuW(menu.0, MF_STRING, command, &HSTRING::from(title))?
                    }
                    None => AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null())?,
                }
            }
        }
        let position = self.menu_position()?;
        follow_dark_mode().context("the menu stays light").log_err();

        // Without the focus the menu would stay open after a click elsewhere, and without the
        // message afterwards it would close at once the next time.
        // SAFETY: the window belongs to this thread, and the menu lives through the call.
        let choice = unsafe {
            if !SetForegroundWindow(self.window).as_bool() {
                log::info!("Windows did not give the menu the focus");
            }
            let choice = TrackPopupMenuEx(
                menu.0,
                (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN).0,
                position.x,
                position.y,
                self.window,
                None,
            );
            PostMessageW(Some(self.window), WM_NULL, WPARAM(0), LPARAM(0)).log_err();
            choice
        };
        drop(menu);

        match choice.0 as usize {
            MENU_OPEN => {
                let installation = Installation::of_this_program()?;
                installation.wake_ide().log_err();
                installation::start(&mut installation.open_command())?;
            }
            MENU_SETTINGS => self.open_popup(Page::Settings),
            MENU_EXIT => self.exit()?,
            _ => {}
        }
        Ok(())
    }

    /// The menu opens at the mouse, or at the icon when it was opened with the keyboard.
    fn menu_position(&self) -> Result<POINT> {
        let mut cursor = POINT::default();
        // SAFETY: the pointer is valid for writes.
        unsafe { GetCursorPos(&mut cursor) }?;
        let identifier = NOTIFYICONIDENTIFIER {
            cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.window,
            uID: ICON_ID,
            ..Default::default()
        };
        // SAFETY: `identifier` has its size set and lives through the call.
        Ok(match unsafe { Shell_NotifyIconGetRect(&identifier) } {
            Ok(icon) if !contains(&icon, cursor) => POINT {
                x: icon.left,
                y: icon.top,
            },
            _ => cursor,
        })
    }

    fn start_check(&self) {
        if self.is_checking.replace(true) {
            return;
        }
        let program = self.program.clone();
        let sender = self.check_sender.clone();
        // A window handle may not move to another thread, a number may.
        let window = self.window.0 as isize;
        thread::spawn(move || {
            if sender.send(check_for_newer_version(&program)).is_err() {
                return;
            }
            // SAFETY: the message carries no pointers. When the window is gone, the call fails.
            unsafe {
                PostMessageW(
                    Some(HWND(window as *mut _)),
                    WM_CHECK_FINISHED,
                    WPARAM(0),
                    LPARAM(0),
                )
            }
            .log_err();
        });
    }

    fn finish_checks(&self) {
        while let Ok(result) = self.check_receiver.try_recv() {
            self.is_checking.set(false);
            let announced = result.and_then(|version| match version {
                Some(version) => self.announce(&version),
                None => Ok(()),
            });
            if let Err(error) = announced {
                log::warn!("failed to check for updates: {error:#}");
            }
        }
    }

    /// Shows a notification, but only once for each version.
    fn announce(&self, version: &Version) -> Result<()> {
        let settings_path = TraySettings::default_path();
        if TraySettings::load(&settings_path)?
            .announced_version
            .as_ref()
            == Some(version)
        {
            return Ok(());
        }
        // Saved first: a notification that is missed is better than one every few hours.
        TraySettings::update(&settings_path, |settings| {
            settings.announced_version = Some(version.clone());
        })?;
        let mut data = self.icon_data(NIF_INFO);
        copy_text(
            &mut data.szInfoTitle,
            &format!("Feather {version} is available"),
        );
        copy_text(&mut data.szInfo, "Click here to see it.");
        data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
        self.notify_shell(NIM_MODIFY, &data)
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        // SAFETY: the icon was loaded by `load_icon` without sharing.
        unsafe { DestroyIcon(self.icon.get()) }.log_err();
    }
}

/// The entries of the icon's menu from the top, with `None` for a separator.
const MENU_ENTRIES: [Option<(usize, &str)>; 4] = [
    Some((MENU_OPEN, "Open Feather")),
    Some((MENU_SETTINGS, "Settings")),
    None,
    Some((MENU_EXIT, "Exit")),
];

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: this value owns the menu, which is no longer shown.
        unsafe { DestroyMenu(self.0) }.log_err();
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the value is zero until `run` stores the pointer to a `TrayIcon` that outlives the
    // window. It is only ever read through shared references.
    let tray = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const TrayIcon).as_ref() };
    tray.and_then(|tray| tray.handle_message(message, wparam, lparam))
        // SAFETY: passes on the arguments that Windows gave.
        .unwrap_or_else(|| unsafe { DefWindowProcW(window, message, wparam, lparam) })
}

/// The DPI of the monitor that shows the taskbar, which can differ from the one at sign-in.
fn taskbar_dpi() -> u32 {
    // SAFETY: the class name is a static string, and the window handle is only used at once.
    unsafe {
        let dpi = match FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            Ok(taskbar) => GetDpiForWindow(taskbar),
            Err(_) => 0,
        };
        if dpi == 0 { GetDpiForSystem() } else { dpi }
    }
}

fn load_icon(instance: HINSTANCE, dpi: u32) -> Result<HICON> {
    // SAFETY: a small number in place of the name selects the resource with that number.
    let icon = unsafe {
        LoadImageW(
            Some(instance),
            PCWSTR(ICON_RESOURCE as *const u16),
            IMAGE_ICON,
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CYSMICON, dpi),
            LR_DEFAULTCOLOR,
        )
    }
    .context("failed to load the icon")?;
    Ok(HICON(icon.0))
}

/// Copies as much of `text` as fits, and ends it with a NUL.
fn copy_text(target: &mut [u16], text: &str) {
    let room = target.len().saturating_sub(1);
    let characters = text.encode_utf16().take(room).chain(std::iter::once(0));
    for (slot, character) in target.iter_mut().zip(characters) {
        *slot = character;
    }
}

fn contains(area: &RECT, point: POINT) -> bool {
    (area.left..area.right).contains(&point.x) && (area.top..area.bottom).contains(&point.y)
}

fn was_closed_by_this_click(popup: &mut Child) -> bool {
    let process = HANDLE(popup.as_raw_handle());
    // SAFETY: `popup` keeps the handle open.
    let result = unsafe { WaitForSingleObject(process, POPUP_CLOSE_LIMIT.as_millis() as u32) };
    if result != WAIT_OBJECT_0 {
        return false;
    }
    match exit_time(process) {
        Ok(exit_time) => {
            // The time can be a little in the future, because the clocks have different steps.
            let age = SystemTime::now()
                .duration_since(exit_time)
                .unwrap_or_default();
            age < POPUP_CLOSED_BY_CLICK + POPUP_CLOSE_LIMIT
        }
        Err(error) => {
            log::error!("failed to find out when the popup was closed: {error:#}");
            false
        }
    }
}

fn exit_time(process: HANDLE) -> Result<SystemTime> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the caller keeps the handle open, and the pointers are valid for writes.
    unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) }?;
    system_time(exit).context("the exit time is before 1970")
}

/// A `FILETIME` counts steps of 100 nanoseconds since 1601.
fn system_time(time: FILETIME) -> Option<SystemTime> {
    const STEPS_UNTIL_1970: u64 = 116_444_736_000_000_000;
    const STEPS_PER_SECOND: u64 = 10_000_000;

    let steps = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let steps = steps.checked_sub(STEPS_UNTIL_1970)?;
    let nanoseconds = (steps % STEPS_PER_SECOND) as u32 * 100;
    Some(UNIX_EPOCH + Duration::new(steps / STEPS_PER_SECOND, nanoseconds))
}

fn check_for_newer_version(program: &Path) -> Result<Option<Version>> {
    let mut command = new_std_command(program);
    command.arg("--check");
    #[allow(
        clippy::disallowed_methods,
        reason = "runs on a thread that has nothing else to do"
    )]
    let output = command.output();
    let output = output.context("failed to start the check")?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse_check_output(&String::from_utf8_lossy(&output.stdout))
}

fn parse_check_output(output: &str) -> Result<Option<Version>> {
    let output = output.trim();
    if output.is_empty() {
        return Ok(None);
    }
    output
        .parse()
        .map(Some)
        .with_context(|| format!("the check printed {output:?}"))
}

/// Makes the menus of this process dark while Windows is, and light again afterwards. Windows
/// documents no function for that, only numbers that programs such as Chromium use too:
/// <https://github.com/chromium/chromium/blob/main/base/win/dark_mode_support.cc>
fn follow_dark_mode() -> Result<()> {
    type Function = unsafe extern "system" fn() -> isize;
    const REFRESH_COLOR_POLICY: usize = 104;
    const SET_PREFERRED_APP_MODE: usize = 135;
    const FLUSH_MENU_THEMES: usize = 136;
    const ALLOW_DARK: i32 = 1;

    // SAFETY: loads a library of Windows from its own folder, which stays loaded.
    let library = unsafe { LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }?;
    let function = |number: usize| {
        // SAFETY: a number in place of the name is how Windows takes it, and no text is read.
        unsafe { GetProcAddress(library, PCSTR(number as *const u8)) }
            .with_context(|| format!("uxtheme.dll has no function {number}"))
    };
    let refresh: Function = function(REFRESH_COLOR_POLICY)?;
    let set_mode = function(SET_PREFERRED_APP_MODE)?;
    let flush: Function = function(FLUSH_MENU_THEMES)?;
    // SAFETY: Windows has had these functions in this form since version 1903 of Windows 10, and
    // Feather needs Windows 11.
    unsafe {
        let set_mode =
            std::mem::transmute::<Function, unsafe extern "system" fn(i32) -> i32>(set_mode);
        set_mode(ALLOW_DARK);
        refresh();
        flush();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTS: [IconStart; 3] = [IconStart::Direct, IconStart::WithIde, IconStart::ByCommand];

    #[test]
    fn the_icon_comes_back_with_the_ide_when_it_starts_with_windows() {
        let off = IconSituation::default();
        let on = IconSituation {
            starts_with_windows: true,
            ..off
        };
        assert_eq!(IconStart::WithIde.step(on), IconStep::ShowIcon);
        assert_eq!(IconStart::WithIde.step(off), IconStep::Nothing);
        for situation in [on, off] {
            assert_eq!(IconStart::ByCommand.step(situation), IconStep::ShowIcon);
            assert_eq!(IconStart::Direct.step(situation), IconStep::ShowIcon);
        }
    }

    #[test]
    fn a_second_start_opens_the_popup_only_for_a_shortcut() {
        for starts_with_windows in [true, false] {
            let running = IconSituation {
                is_running: true,
                starts_with_windows,
                ..IconSituation::default()
            };
            for start in STARTS {
                assert_eq!(start.step(running), IconStep::Nothing, "{start:?}");
            }
            let from_shortcut = IconSituation {
                from_shortcut: true,
                ..running
            };
            assert_eq!(IconStart::Direct.step(from_shortcut), IconStep::OpenPopup);
        }
    }

    #[test]
    fn the_ide_brings_no_icon_during_an_installation_or_as_administrator() {
        let free = IconSituation {
            starts_with_windows: true,
            ..IconSituation::default()
        };
        for situation in [
            IconSituation {
                setup_is_running: true,
                ..free
            },
            IconSituation {
                is_administrator: true,
                ..free
            },
        ] {
            assert_eq!(IconStart::WithIde.step(situation), IconStep::Nothing);
            assert!(matches!(
                IconStart::ByCommand.step(situation),
                IconStep::Refuse(_)
            ));
            // The installer itself starts the icon at its end.
            assert_eq!(IconStart::Direct.step(situation), IconStep::ShowIcon);
        }
    }

    #[test]
    fn the_installer_holds_the_mutex_that_is_looked_for() -> Result<()> {
        let script = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../zed/resources/windows/zed.iss"),
        )?;
        assert!(script.contains("SetupMutex={#AppMutex}Setup"));
        assert!(setup_mutex().ends_with("-Instance-MutexSetup"));
        Ok(())
    }

    #[test]
    fn windows_has_the_functions_for_a_dark_menu() {
        follow_dark_mode().unwrap();
    }

    #[test]
    fn long_texts_are_cut_to_the_room_they_have() {
        let mut target = [0xFFFFu16; 5];
        copy_text(&mut target, "ab");
        assert_eq!(target[..3], [0x61, 0x62, 0]);
        copy_text(&mut target, "abcdefgh");
        assert_eq!(target, [0x61, 0x62, 0x63, 0x64, 0]);
    }

    #[test]
    fn file_times_are_converted() {
        assert_eq!(system_time(FILETIME::default()), None);
        // 2026-12-22 00:00:00.5 UTC.
        let seconds = 1_797_897_600u64;
        let steps = seconds * 10_000_000 + 5_000_000 + 116_444_736_000_000_000;
        assert_eq!(
            system_time(FILETIME {
                dwLowDateTime: steps as u32,
                dwHighDateTime: (steps >> 32) as u32,
            }),
            Some(UNIX_EPOCH + Duration::from_millis(seconds * 1000 + 500))
        );
    }

    #[test]
    fn the_exit_time_of_a_process_is_recent() -> Result<()> {
        let system_folder =
            PathBuf::from(std::env::var_os("SystemRoot").context("no Windows folder")?)
                .join("System32");
        #[allow(clippy::disallowed_methods, reason = "a test may block")]
        let child = new_std_command(system_folder.join("hostname.exe"))
            .stdout(std::process::Stdio::null())
            .spawn();
        let mut child = child?;
        child.wait()?;

        let age = SystemTime::now()
            .duration_since(exit_time(HANDLE(child.as_raw_handle()))?)
            .unwrap_or_default();
        assert!(age < Duration::from_secs(60), "{age:?}");
        Ok(())
    }

    #[test]
    fn the_check_prints_a_version_or_nothing() -> Result<()> {
        assert_eq!(parse_check_output("\r\n")?, None);
        assert_eq!(
            parse_check_output("0.1.0-pre.10\r\n")?,
            Some(Version::parse("0.1.0-pre.10")?)
        );
        assert!(parse_check_output("something else").is_err());
        Ok(())
    }

    #[test]
    fn a_point_on_the_right_edge_is_outside() {
        let area = RECT {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        assert!(contains(&area, POINT { x: 10, y: 20 }));
        assert!(!contains(&area, POINT { x: 30, y: 20 }));
        assert!(!contains(&area, POINT { x: 15, y: 40 }));
    }
}
