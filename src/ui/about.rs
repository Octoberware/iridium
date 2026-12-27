//! The About window: app icon, version and build details, drawn over whichever
//! screen is showing

use std::sync::LazyLock;

use iced::widget::{
    Space, button, center, column, container, image, mouse_area, opaque, row, text,
};
use iced::{Alignment, Element, Fill, Length};

use crate::app::Message;
use crate::appearance::theme;
use crate::{GIT_HASH, VERSION};

const WIDTH: f32 = 320.0;
const ICON_SIZE: f32 = 112.0;

/// Built once: every `Handle::from_bytes` call gets a new ID, which would make
/// the renderer decode the image again on each redraw.
static ICON: LazyLock<image::Handle> =
    LazyLock::new(|| image::Handle::from_bytes(include_bytes!("../../assets/logo.png").as_slice()));

pub fn view<'a>() -> Element<'a, Message> {
    let platform = format!("{} {}", std::env::consts::OS, std::env::consts::ARCH);

    let details = column![
        detail("version", VERSION),
        detail("commit", GIT_HASH),
        detail("platform", platform),
        detail("license", env!("CARGO_PKG_LICENSE")),
    ]
    .spacing(4);

    let close = button(text("close").size(12))
        .style(theme::button::secondary)
        .padding([3, 10])
        .on_press(Message::CloseAbout);

    let modal = container(
        column![
            image(ICON.clone()).width(ICON_SIZE).height(ICON_SIZE),
            text("iridium")
                .size(22)
                .font(theme::FONT_BOLD)
                .style(theme::text::primary),
            details,
            close,
        ]
        .spacing(14)
        .align_x(Alignment::Center),
    )
    .padding(20)
    .width(Length::Fixed(WIDTH))
    .style(theme::container::modal);

    // The inner `opaque` keeps clicks on the window from reaching the backdrop,
    // and the outer one keeps clicks on the backdrop from reaching the screen.
    opaque(
        mouse_area(center(opaque(modal)).style(theme::container::backdrop))
            .on_press(Message::CloseAbout),
    )
}

/// `label          value`
fn detail<'a>(label: &'a str, value: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    row![
        text(label).style(theme::text::timestamp),
        Space::new().width(Fill),
        text(value).style(theme::text::primary),
    ]
    .into()
}
