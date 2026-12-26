//! The WebView2 environment of the window: the one the window code (wry)
//! would make, except that crash reports are never sent.
//!
//! When one of its processes crashes, WebView2 writes a dump of its memory
//! and, depending on the diagnostic data setting of Windows, sends it to
//! Microsoft. The screens show values of the compared files, so a dump can
//! hold them. `IsCustomCrashReportingEnabled` is the documented way to keep
//! the dumps on this PC, but wry has no setting for it, so the environment
//! is made here and handed over. The dumps left on this PC are removed the
//! next time the app starts (`cdr_service::crash::remove_webview_records`).
//!
//! - With an environment handed over, wry uses none of its own settings for
//!   one. `options` therefore repeats what `create_environment` of wry 0.58
//!   sets: compare the two when wry is updated.
//! - Two running apps cannot use one data folder with different settings:
//!   the window of the one started last is not made. Versions up to 1.1.0
//!   use the app's folder itself, so this one has a folder of its own.
//!   Change `DIR` whenever a setting made here changes.

use std::path::Path;
use std::sync::mpsc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Environment, ICoreWebView2EnvironmentOptions,
    COREWEBVIEW2_SCROLLBAR_STYLE_DEFAULT,
};
use webview2_com::{CoreWebView2EnvironmentOptions, CreateCoreWebView2EnvironmentCompletedHandler};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_POINTER, E_UNEXPECTED};
use windows::Win32::Globalization::{
    GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_ALLOW_NEUTRAL_NAMES, MAX_LOCALE_NAME,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

/// The folder for WebView2's data, in the app's folder in the user's profile.
pub const DIR: &str = "webview2";

fn options(browser_args: &str) -> CoreWebView2EnvironmentOptions {
    let options = CoreWebView2EnvironmentOptions::default();
    // The options were made just above, nothing else uses them; the length
    // of `lang` is passed with it.
    unsafe {
        options.set_is_custom_crash_reporting_enabled(true); // the one difference from wry
        options.set_additional_browser_arguments(browser_args.to_string());
        options.set_are_browser_extensions_enabled(false);
        let mut lang = [0u16; MAX_LOCALE_NAME as usize];
        let len = LCIDToLocaleName(u32::from(GetUserDefaultUILanguage()), Some(&mut lang), LOCALE_ALLOW_NEUTRAL_NAMES);
        // The length counts the closing 0; it is 0 on failure, which leaves
        // the language to WebView2.
        let len = usize::try_from(len).unwrap_or(0).saturating_sub(1);
        options.set_language(String::from_utf16_lossy(&lang[..len]));
        options.set_scroll_bar_style(COREWEBVIEW2_SCROLLBAR_STYLE_DEFAULT);
    }
    options
}

/// Makes the environment. To be called on the UI thread. `browser_args` are
/// the ones of the window in tauri.conf.json.
pub fn create(data_dir: &Path, browser_args: &str) -> webview2_com::Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    // On the UI thread, with arguments that live until the call returns; the
    // options and the handler are kept by WebView2 until it has answered.
    unsafe {
        // No window has been made yet, so nothing has initialized COM here.
        // Doing it twice does no harm, so the answer does not matter.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(data_dir),
            &ICoreWebView2EnvironmentOptions::from(options(browser_args)),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, environment| {
                let made = code.and_then(|()| environment.ok_or_else(|| E_POINTER.into()));
                tx.send(made).map_err(|_| E_UNEXPECTED.into())
            })),
        )?;
    }
    Ok(webview2_com::wait_with_pump(rx)??)
}
