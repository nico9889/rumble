//! "About Rumble" in the Settings menu: which version this is, and under what license.

use std::sync::Arc;

use gpui::{div, img, prelude::*, px, App, FontWeight, Image, ImageFormat, Window};
use gpui_component::clipboard::Clipboard;
use gpui_component::{h_flex, v_flex, ActiveTheme, WindowExt};

use crate::version::VERSION;

const WIDTH: f32 = 340.0;
const ICON_SIZE: f32 = 96.0;
const ICON: &[u8] = include_bytes!("../../../../packaging/linux/me.nico9889.rumble.svg");

pub(crate) fn open_about(window: &mut Window, cx: &mut App) {
    let icon = Arc::new(Image::from_bytes(ImageFormat::Svg, ICON.to_vec()));
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        dialog.title("About Rumble").w(px(WIDTH)).child(
            v_flex()
                .items_center()
                .gap_3()
                .pb_2()
                .child(img(icon.clone()).size(px(ICON_SIZE)))
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Rumble"))
                .child(
                    h_flex()
                        .gap_1()
                        .debug_selector(|| "about-version".into())
                        .child(version_text())
                        .child(Clipboard::new("copy-version").value(format!("Rumble {VERSION}"))),
                )
                .child(div().text_sm().text_color(muted).child("A client for Mumble servers"))
                .child(div().text_sm().text_color(muted).child(concat!("License: ", env!("CARGO_PKG_LICENSE")))),
        )
    });
}

pub(crate) fn version_text() -> String {
    format!("Version {VERSION}")
}

#[cfg(test)]
mod tests {
    use gpui::{Empty, TestAppContext};
    use gpui_component::Root;

    use super::*;

    #[gpui::test]
    async fn the_dialog_shows_the_version(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let content = cx.new(|_| Empty);
            Root::new(content, window, cx)
        });
        cx.update(open_about);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
