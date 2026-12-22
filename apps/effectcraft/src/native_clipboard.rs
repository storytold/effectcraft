use craft_host::Wake;
use craft_platform::clipboard::{Clipboard, ClipboardLimits, ClipboardProbe, SVG, SystemClipboard, URI_LIST};
use effectcraft_ui_egui::{ClipboardSvgOffer, Hooks};
use std::sync::{Arc, mpsc};
use winit::window::Window;

pub fn install(hooks: &mut Hooks, ctx: &egui::Context, window: Option<Arc<Window>>) -> Option<ClipboardProbe> {
    let (requests, pending) = mpsc::sync_channel::<(Option<String>, Option<Arc<egui::ColorImage>>, mpsc::Sender<ClipboardSvgOffer>)>(1);
    let read_window = window.clone();
    let repaint = ctx.clone();
    std::thread::Builder::new()
        .name("effectcraft-native-clipboard".into())
        .spawn(move || {
            let mut limits = ClipboardLimits::DEFAULT;
            limits.text_bytes = 64 << 20;
            let mut clipboard = Clipboard::new(SystemClipboard::new().with_wayland_display(read_window)).limits(limits);
            while let Ok((event_text, bitmap, answer)) = pending.recv() {
                let result = read_offer(&mut clipboard, event_text.as_deref(), bitmap.as_deref());
                if answer.send(result).is_ok() {
                    repaint.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::RequestPaintWhileHidden);
                }
            }
        })
        .ok()?;
    hooks.clipboard_svg = Some(Box::new(move |event_text, bitmap| {
        let (answer, result) = mpsc::channel();
        requests.try_send((event_text, bitmap, answer)).ok()?;
        Some(result)
    }));
    let repaint = ctx.clone();
    ClipboardProbe::start(
        Box::new(move || Box::new(SystemClipboard::new().with_wayland_display(window))),
        vec![SVG, URI_LIST],
        Wake::new(move || repaint.request_repaint()),
    )
}

fn read_offer(clipboard: &mut Clipboard, event_text: Option<&str>, bitmap: Option<&egui::ColorImage>) -> ClipboardSvgOffer {
    let (text, text_error) = match clipboard.read_text() {
        Ok(text) => (text, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let matches_event = |current: Option<&str>| event_text.is_none_or(|event| current.is_some_and(|current| event.lines().eq(current.lines())));
    if text_error.is_none() && !matches_event(text.as_deref()) {
        return ClipboardSvgOffer { changed: true, ..Default::default() };
    }
    let read = clipboard.try_read_later(&[SVG]);
    if let Some(image) = bitmap
        && (read.as_ref().is_ok_and(Option::is_some) || text.is_some())
        && !original_bitmap(clipboard, image)
    {
        return ClipboardSvgOffer { changed: true, ..Default::default() };
    }
    let svg = read
        .and_then(|read| read.map_or(Ok(None), |read| read()))
        .map_err(|error| error.to_string())
        .and_then(|svg| svg.map(|flavor| String::from_utf8(flavor.data)).transpose().map_err(|error| error.to_string()));
    // A bitmap belongs to the captured input event; a file list read later could
    // belong to a different clipboard owner. SVG retains its existing priority.
    let files = if bitmap.is_none() && text_error.is_none() && !svg.as_ref().is_ok_and(Option::is_some) { clipboard.read_files() } else { Ok(None) };
    let has_files = files.as_ref().is_ok_and(Option::is_some);
    if svg.as_ref().is_ok_and(Option::is_some) || has_files {
        match clipboard.read_text() {
            Ok(current) if !matches_event(current.as_deref()) || text_error.is_none() && text != current => {
                return ClipboardSvgOffer { changed: true, ..Default::default() };
            }
            Err(_) if has_files => return ClipboardSvgOffer { changed: true, ..Default::default() },
            _ => {}
        }
        if bitmap.is_some_and(|image| !original_bitmap(clipboard, image)) {
            return ClipboardSvgOffer { changed: true, ..Default::default() };
        }
    }
    let (svg, svg_error) = match svg {
        Ok(svg) => (svg, None),
        Err(error) => (None, Some(error)),
    };
    let (files, file_error) = match files {
        Ok(files) => (files, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let error = if svg.is_some() || files.is_some() { None } else { svg_error.or(file_error).or(text_error) };
    ClipboardSvgOffer { svg, files, text, error, changed: false }
}

fn original_bitmap(clipboard: &mut Clipboard, image: &egui::ColorImage) -> bool {
    let Ok(Some(current)) = clipboard.read_image() else { return false };
    image.size == [current.width as usize, current.height as usize]
        && image.pixels.iter().copied().eq(current.rgba.as_chunks::<4>().0.iter().map(|&[r, g, b, a]| egui::Color32::from_rgba_unmultiplied(r, g, b, a)))
}
