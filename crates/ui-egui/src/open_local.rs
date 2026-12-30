//! `Event::OpenUrl` routing for local files and folders.
//!
//! `egui::Context::open_url` goes through `webbrowser`, which queries the default web browser
//! on Windows, macOS and Linux even for `file://` URLs. On desktop builds, local `file:///` URLs
//! are decoded to filesystem paths and handed to `craft_platform::open::open_external` so the
//! operating system uses the user's default file manager (including third-party ones registered
//! via `inode/directory`, macOS default folder handler or Windows `ShellExecute` association) or
//! default application. Non-`file://` URLs, and all URLs on the web build, still go to the
//! browser.

/// Open `url`: a local `file:///` URL with the OS default file manager or application on desktop,
/// and anything else in the browser. Errors from local `file://` URLs are returned instead of
/// silently falling back to the web browser.
pub(crate) fn open(ctx: &egui::Context, url: String) -> Result<(), String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        open_with(url, cfg!(target_os = "windows"), craft_platform::open::open_external, |web_url| {
            ctx.open_url(egui::OpenUrl::new_tab(web_url));
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        ctx.open_url(egui::OpenUrl::new_tab(url));
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn open_with(url: String, windows: bool, open_path: impl FnOnce(&str) -> Result<(), String>, open_browser: impl FnOnce(String)) -> Result<(), String> {
    if let Some(rest) = strip_file_scheme(&url) {
        let path = local_path_from_rest(rest, windows).ok_or_else(|| crate::i18n::tr_args("Could not open {}: not a valid local file URL", &[&url]))?;
        return open_path(&path).map_err(|e| crate::i18n::tr_args("Could not open {}: {}", &[&path, &e]));
    }
    open_browser(url);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn strip_file_scheme(url: &str) -> Option<&str> {
    let scheme = url.get(..7)?;
    if scheme.eq_ignore_ascii_case("file://") { url.get(7..) } else { None }
}

/// Decode the part after `file://` into a local filesystem path.
///
/// Rejects non-empty hosts (anything not starting with `/`), malformed percent escapes, invalid
/// UTF-8 and NUL bytes. On Windows, strips the leading slash before a drive letter
/// (`file:///C:/…` -> `C:\…`), rejects `//…` UNC-like paths and converts `/` to `\`.
#[cfg(not(target_arch = "wasm32"))]
fn local_path_from_rest(rest: &str, windows: bool) -> Option<String> {
    if !rest.starts_with('/') {
        return None;
    }
    let decoded = percent_decode(rest)?;
    if windows {
        if decoded.starts_with("//") {
            return None;
        }
        let bytes = decoded.as_bytes();
        let is_drive = bytes.get(1).is_some_and(u8::is_ascii_alphabetic) && bytes.get(2) == Some(&b':');
        let path = if is_drive { decoded.get(1..).unwrap_or_default() } else { decoded.as_str() };
        Some(path.replace('/', "\\"))
    } else {
        Some(decoded)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let decoded = if b == b'%' {
            let high = bytes.get(i.checked_add(1)?).and_then(|c| char::from(*c).to_digit(16))?;
            let low = bytes.get(i.checked_add(2)?).and_then(|c| char::from(*c).to_digit(16))?;
            i = i.checked_add(3)?;
            u8::try_from(high * 16 + low).ok()?
        } else {
            i = i.checked_add(1)?;
            b
        };
        if decoded == 0 {
            return None;
        }
        out.push(decoded);
    }
    String::from_utf8(out).ok()
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::{local_path_from_rest, open_with, strip_file_scheme};

    fn local_path(url: &str, windows: bool) -> Option<String> {
        strip_file_scheme(url).and_then(|rest| local_path_from_rest(rest, windows))
    }

    #[test]
    fn decodes_local_file_urls_for_each_platform() {
        assert_eq!(local_path("file:///home/ann/a%23b%25c%3Fd.mov", false).as_deref(), Some("/home/ann/a#b%c?d.mov"));
        assert_eq!(local_path("file:///Users/ann/Caf%C3%A9/My%20Clips", false).as_deref(), Some("/Users/ann/Café/My Clips"));
        assert_eq!(local_path("FILE:///tmp/plain", false).as_deref(), Some("/tmp/plain"));
        assert_eq!(local_path("file:///C:/media/clip.mov", false).as_deref(), Some("/C:/media/clip.mov"));
        assert_eq!(local_path("file:///C:/Users/Ann/My%20Clips/clip%201.mov", true).as_deref(), Some(r"C:\Users\Ann\My Clips\clip 1.mov"));
        assert_eq!(local_path("file:///C:/", true).as_deref(), Some(r"C:\"));
    }

    #[test]
    fn rejects_hosts_unc_nul_and_malformed_file_urls() {
        assert_eq!(local_path("file://example.com/share/clip.mov", false), None);
        assert_eq!(local_path("file://localhost/tmp/a", false), None);
        assert_eq!(local_path("file:////server/share/a", true), None);
        assert_eq!(local_path("file:///tmp/bad%00name", false), None);
        assert_eq!(local_path("file:///tmp/bad%2", false), None);
        assert_eq!(local_path("file:///tmp/bad%ZZ", false), None);
        assert_eq!(local_path("file:///tmp/%FF", false), None);
        assert_eq!(local_path("https://getartcraft.com/", false), None);
    }

    #[test]
    fn routes_local_files_to_os_and_web_urls_to_browser() {
        let mut os_calls = Vec::new();
        let mut browser_calls = Vec::new();
        open_with(
            "file:///tmp/My%20Clips".into(),
            false,
            |p| {
                os_calls.push(p.to_string());
                Ok(())
            },
            |u| browser_calls.push(u),
        )
        .unwrap();
        assert_eq!(os_calls, ["/tmp/My Clips"]);
        assert!(browser_calls.is_empty());

        let mut os_calls = Vec::new();
        let mut browser_calls = Vec::new();
        open_with(
            "https://getartcraft.com/".into(),
            false,
            |p| {
                os_calls.push(p.to_string());
                Ok(())
            },
            |u| browser_calls.push(u),
        )
        .unwrap();
        assert!(os_calls.is_empty());
        assert_eq!(browser_calls, ["https://getartcraft.com/"]);
    }

    #[test]
    fn local_file_errors_do_not_fall_back_to_browser() {
        let mut browser_calls = Vec::new();
        let err = open_with("file:///tmp/Clips".into(), false, |_| Err("xdg-open missing".into()), |u| browser_calls.push(u));
        assert!(err.is_err());
        assert!(browser_calls.is_empty());

        let mut browser_calls = Vec::new();
        let err = open_with("file://evil.example/share".into(), false, |_| Ok(()), |u| browser_calls.push(u));
        assert!(err.is_err());
        assert!(browser_calls.is_empty());
    }
}
