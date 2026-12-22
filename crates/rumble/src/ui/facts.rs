//! Lists of a label and a value, as in the details of a user and the server information.

use gpui::{div, prelude::*, px, AnyElement, App};
use gpui_component::{h_flex, v_flex, ActiveTheme};

use crate::net::{PacketCount, Ping};

pub(super) fn fact_list(facts: Vec<(&'static str, String)>, cx: &App) -> AnyElement {
    v_flex()
        .gap_1()
        .text_sm()
        .children(facts.into_iter().map(|(label, value)| {
            h_flex()
                .gap_2()
                .items_start()
                .child(div().w(px(100.0)).flex_shrink_0().text_color(cx.theme().muted_foreground).child(label))
                .child(div().flex_1().min_w_0().child(value))
        }))
        .into_any_element()
}

pub(crate) fn bandwidth_text(bits_per_second: u32) -> String {
    format!("{:.1} kbit/s", bits_per_second as f32 / 1000.0)
}

pub(super) fn ping_text(ping: Ping) -> String {
    match ping.time {
        Some((average, deviation)) => format!("{average:.1} ms (deviation {deviation:.1} ms)"),
        None => "Not measured".to_string(),
    }
}

pub(super) fn packet_text(count: PacketCount) -> String {
    match count.late_and_lost_percent() {
        Some((late, lost)) => format!("{} (late {late:.1}%, lost {lost:.1}%)", count.good),
        None => "None".to_string(),
    }
}
