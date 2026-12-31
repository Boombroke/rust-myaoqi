//! One private WebView2 child owned by the winit UI thread. No debug port or
//! process discovery. Credentials go directly to the provider's HTTPS page.
use crate::LoginState;
use aoqi_protocol::LoginSessionCookie;
use std::path::Path;

#[cfg(any(windows, test))]
fn trusted_url(raw: &str) -> Option<url::Url> {
    let mut u = url::Url::parse(raw).ok()?;
    if !u.username().is_empty()
        || u.password().is_some()
        || u.port().is_some()
        || !matches!(u.scheme(), "http" | "https")
    {
        return None;
    }
    match u.host_str()? {
        "account.100bt.com"
        | "aoqi.100bt.com"
        | "www.100bt.com"
        | "passport.100bt.com"
        | "ptlogin2.qq.com"
        | "xui.ptlogin2.qq.com"
        | "graph.qq.com"
        | "open.weixin.qq.com" => (),
        _ => return None,
    }
    u.set_scheme("https").ok()?;
    Some(u)
}

#[cfg(not(windows))]
pub struct EmbeddedLoginSession;
#[cfg(not(windows))]
impl EmbeddedLoginSession {
    pub fn start(_: isize, _: &str, _: &Path) -> std::result::Result<Self, String> {
        Err("当前系统不支持内置登录".into())
    }
    pub fn poll(&self, _: Option<[i32; 4]>, _: bool) -> LoginState {
        LoginState::Cancelled
    }
    pub fn take_captured_cookies(&self) -> Option<Vec<LoginSessionCookie>> {
        None
    }
    pub fn cancel(&mut self) {}
    pub fn shutdown(self) {}
}

#[cfg(windows)]
pub use native::EmbeddedLoginSession;

#[cfg(windows)]
mod native {
    use super::*;
    use crate::{
        cookie_jar::is_aoqi_cookie_domain,
        ephemeral::{
            create_ephemeral_profile_dir, has_primary_login_cookie, is_aoqi_play_url,
            remove_dir_with_retries, validate_login_url,
        },
        AuthError, CookieJarStore,
    };
    use std::{
        cell::{Cell, RefCell},
        path::PathBuf,
        rc::Rc,
        time::{Duration, Instant},
    };
    use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
    use windows::{
        core::{w, Interface, Result as WinResult, BOOL, HSTRING, PCWSTR, PWSTR},
        Win32::{
            Foundation::{E_POINTER, HWND, RECT},
            System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
            UI::{
                HiDpi::GetDpiForWindow,
                WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, MoveWindow, ShowWindow, SW_HIDE, SW_SHOWNA,
                    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
                },
            },
        },
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }

    #[derive(Default)]
    struct Shared {
        controller: RefCell<Option<ICoreWebView2Controller>>,
        bounds: Cell<Option<(RECT, bool, u32)>>,
        error: RefCell<Option<String>>,
        pending: Cell<bool>,
        last: Cell<Option<Instant>>,
        callback: RefCell<Vec<LoginSessionCookie>>,
        captured: RefCell<Option<Vec<LoginSessionCookie>>>,
    }
    impl Shared {
        fn check(&self, res: WinResult<()>) {
            if let Err(e) = res {
                self.error.replace(Some(format!(
                    "内置登录组件异常（0x{:08X}），请检查 WebView2 运行时",
                    e.code().0
                )));
            }
        }
    }

    // The official form sits at the center of a fixed 960px document.
    // Clip the child surface without injecting scripts or touching the form.
    struct Viewport(HWND);
    impl Drop for Viewport {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    pub struct EmbeddedLoginSession {
        inner: Rc<Shared>,
        viewport: Viewport,
        started: Instant,
        profile: PathBuf,
        cancelled: bool,
        _apartment: Apartment,
    }

    impl EmbeddedLoginSession {
        pub fn start(parent: isize, raw: &str, temp: &Path) -> std::result::Result<Self, String> {
            if parent == 0 {
                return Err("游戏窗口尚未就绪".into());
            }
            let url = trusted_url(raw)
                .and_then(|u| validate_login_url(u.as_str()).ok())
                .ok_or("已拦截非官方登录地址")?;
            // winit and WebView2 share the STA message pump. Never block it waiting for callbacks.
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
                .map_err(|_| "登录组件无法初始化 COM")?;
            let apartment = Apartment;
            let child = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                    0,
                    0,
                    0,
                    0,
                    Some(HWND(parent as _)),
                    None,
                    None,
                    None,
                )
            }
            .map_err(|_| "无法创建登录显示区")?;
            let viewport = Viewport(child);
            let profile = create_ephemeral_profile_dir(temp).map_err(|_| "无法建立临时登录目录")?;
            let session = Self {
                inner: Rc::default(),
                viewport,
                started: Instant::now(),
                profile,
                cancelled: false,
                _apartment: apartment,
            };
            let weak = Rc::downgrade(&session.inner);
            unsafe {
                let ready = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
                    move |result, env| {
                        let Some(state) = weak.upgrade() else {
                            return Ok(());
                        };
                        state.check((|| {
                            result?;
                            let env = env.ok_or(E_POINTER)?.cast::<ICoreWebView2Environment10>()?;
                            let opts = env.CreateCoreWebView2ControllerOptions()?;
                            opts.SetIsInPrivateModeEnabled(true)?;
                            let created = CreateCoreWebView2ControllerCompletedHandler::create(
                                Box::new(move |result, controller| {
                                    let Some(state) = weak.upgrade() else {
                                        if let Some(c) = controller {
                                            let _ = c.Close();
                                        }
                                        return Ok(());
                                    };
                                    state.check((|| {
                                        result?;
                                        let controller = controller.ok_or(E_POINTER)?;
                                        state.controller.replace(Some(controller.clone()));
                                        configure(&state, &controller, url.as_str())
                                    })());
                                    Ok(())
                                }),
                            );
                            env.CreateCoreWebView2ControllerWithOptions(child, &opts, &created)
                        })());
                        Ok(())
                    },
                ));
                CreateCoreWebView2EnvironmentWithOptions(
                    PCWSTR::null(),
                    &HSTRING::from(session.profile.as_os_str()),
                    None,
                    &ready,
                )
                .map_err(|_| "无法加载内置登录，请检查 WebView2 运行时")?;
            }
            Ok(session)
        }

        pub fn poll(&self, rect: Option<[i32; 4]>, full: bool) -> LoginState {
            if self.cancelled {
                return LoginState::Cancelled;
            }
            let s = &self.inner;
            if let Some(cookies) = s.captured.borrow().as_ref() {
                return LoginState::Succeeded {
                    cookie_count: cookies.len(),
                };
            }
            if let Some(err) = s.error.borrow().as_ref() {
                return LoginState::Failed(err.clone());
            }
            if self.started.elapsed() >= Duration::from_secs(600) {
                return LoginState::Failed(AuthError::Timeout.to_string());
            }
            let Some(c) = s.controller.borrow().clone() else {
                return LoginState::Launching;
            };
            let bounds = rect
                .map(|[left, top, right, bottom]| RECT {
                    left,
                    top,
                    right,
                    bottom,
                })
                .filter(|r| r.bottom > r.top && r.right > r.left);
            let host = self.viewport.0;
            let dpi = unsafe { GetDpiForWindow(host) }.max(1);
            let layout = bounds.map(|r| (r, full, dpi));
            if s.bounds.replace(layout) != layout {
                unsafe {
                    if let Some(r) = bounds {
                        let width = r.right - r.left;
                        let height = r.bottom - r.top;
                        let (page_w, page_h) = if full { (960., 560.) } else { (520., 400.) };
                        let scale = (width as f64 / page_w).min(height as f64 / page_h);
                        let document_width = (960. * scale).ceil() as i32;
                        let document_height = (560. * scale).ceil() as i32;
                        let left = (width - document_width) / 2;
                        let top = if full {
                            (height - document_height) / 2
                        } else {
                            (height - (585. * scale).round() as i32) / 2
                        };
                        s.check(MoveWindow(host, r.left, r.top, width, height, true));
                        s.check(c.SetZoomFactor(scale * 96. / f64::from(dpi)));
                        s.check(c.SetBounds(RECT {
                            left,
                            top,
                            right: left + document_width,
                            bottom: top + document_height,
                        }));
                        let _ = ShowWindow(host, SW_SHOWNA);
                    } else {
                        let _ = ShowWindow(host, SW_HIDE);
                    }
                    s.check(c.SetIsVisible(bounds.is_some()));
                    let _ = c.NotifyParentWindowPositionChanged();
                }
            }
            if !s.pending.get()
                && s.last
                    .get()
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
            {
                s.last.set(Some(Instant::now()));
                s.pending.set(true);
                s.check(read_session(s, &c));
            }
            LoginState::WaitingUserLogin {
                url: String::new(),
                browser: "内置登录".into(),
            }
        }
        pub fn take_captured_cookies(&self) -> Option<Vec<LoginSessionCookie>> {
            self.inner.captured.take()
        }
        /// At process exit a detached cleanup thread may never get scheduled.
        pub fn shutdown(mut self) {
            self.cancel();
            remove_dir_with_retries(&self.profile);
            self.profile.clear();
        }

        pub fn cancel(&mut self) {
            self.cancelled = true;
            if let Some(c) = self.inner.controller.take() {
                unsafe {
                    let _ = c.Close();
                }
            }
        }
    }
    impl Drop for EmbeddedLoginSession {
        fn drop(&mut self) {
            self.cancel();
            if self.profile.as_os_str().is_empty() {
                return;
            }
            let profile = self.profile.clone();
            let _ = std::thread::Builder::new()
                .name("login-cleanup".into())
                .spawn(move || remove_dir_with_retries(&profile));
        }
    }

    fn configure(s: &Rc<Shared>, controller: &ICoreWebView2Controller, url: &str) -> WinResult<()> {
        unsafe {
            controller.SetIsVisible(false)?;
            let web = controller.CoreWebView2()?;
            let settings = web.Settings()?.cast::<ICoreWebView2Settings4>()?;
            settings.SetIsPasswordAutosaveEnabled(false)?;
            settings.SetIsGeneralAutofillEnabled(false)?;
            settings.SetAreDevToolsEnabled(false)?;
            settings.SetAreDefaultContextMenusEnabled(false)?;
            settings.SetIsStatusBarEnabled(false)?;
            settings.SetIsWebMessageEnabled(false)?;
            settings.SetIsZoomControlEnabled(false)?;
            let mut token = 0;
            let weak = Rc::downgrade(s);
            web.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |sender, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut ptr = PWSTR::null();
                    args.Uri(&mut ptr)?;
                    let raw = take_pwstr(ptr);
                    let Some(target) = trusted_url(&raw) else {
                        return args.SetCancel(true);
                    };
                    if target.as_str() != raw && raw.starts_with("http:") {
                        args.SetCancel(true)?;
                        return sender
                            .ok_or(E_POINTER)?
                            .Navigate(&HSTRING::from(target.as_str()));
                    }
                    if is_aoqi_play_url(&raw) {
                        if let Some(s) = weak.upgrade() {
                            s.callback
                                .replace(CookieJarStore::parse_cookies_from_callback_url(&raw));
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            web.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                    let args = args.ok_or(E_POINTER)?;
                    args.SetHandled(true)?;
                    let mut ptr = PWSTR::null();
                    args.Uri(&mut ptr)?;
                    if let Some(url) = trusted_url(&take_pwstr(ptr)) {
                        sender
                            .ok_or(E_POINTER)?
                            .Navigate(&HSTRING::from(url.as_str()))?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let weak = Rc::downgrade(s);
            web.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut ok = BOOL::default();
                    args.IsSuccess(&mut ok)?;
                    if !ok.as_bool() {
                        let mut code = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                        args.WebErrorStatus(&mut code)?;
                        if code != COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                            if let Some(s) = weak.upgrade() {
                                s.error
                                    .replace(Some("百田登录页加载失败，请检查网络并重试".into()));
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            web.Navigate(&HSTRING::from(url))
        }
    }

    fn read_session(s: &Rc<Shared>, c: &ICoreWebView2Controller) -> WinResult<()> {
        let weak = Rc::downgrade(s);
        unsafe {
            let manager = c
                .CoreWebView2()?
                .cast::<ICoreWebView2_2>()?
                .CookieManager()?;
            let done = GetCookiesCompletedHandler::create(Box::new(move |result, list| {
                let Some(s) = weak.upgrade() else {
                    return Ok(());
                };
                s.pending.set(false);
                s.check((|| {
                    result?;
                    let list = list.ok_or(E_POINTER)?;
                    let mut n = 0;
                    list.Count(&mut n)?;
                    let mut jar = CookieJarStore::new();
                    for i in 0..n {
                        let c = list.GetValueAtIndex(i)?;
                        let mut p = PWSTR::null();
                        c.Domain(&mut p)?;
                        let domain = take_pwstr(p);
                        if !is_aoqi_cookie_domain(&domain) {
                            continue;
                        }
                        c.Name(&mut p)?;
                        let name = take_pwstr(p);
                        c.Value(&mut p)?;
                        let value = take_pwstr(p);
                        c.Path(&mut p)?;
                        let path = take_pwstr(p);
                        jar.set_cookie(LoginSessionCookie {
                            name,
                            value,
                            domain,
                            path,
                        });
                    }
                    jar.merge_cookies(s.callback.borrow().clone());
                    if has_primary_login_cookie(&jar) {
                        s.captured.replace(Some(jar.all_cookies().to_vec()));
                    }
                    Ok(())
                })());
                Ok(())
            }));
            manager.GetCookies(PCWSTR::null(), &done)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_login_restricts_hosts_and_upgrades_flash_requests() {
        assert_eq!(
            trusted_url("http://account.100bt.com/game/auth/login.html")
                .unwrap()
                .scheme(),
            "https"
        );
        for url in [
            "https://account.100bt.com.evil.invalid",
            "file:///foo",
            "https://aoqi.100bt.com:444/",
            "https://user@aoqi.100bt.com/",
            "javascript:alert(1)",
            "https://example.org/?site=aoqi.100bt.com",
        ] {
            assert!(trusted_url(url).is_none());
        }
    }
}
