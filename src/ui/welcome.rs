use iced::widget::{button, center, column, container, text, text_input};
use iced::{Element, Fill, Length};

use crate::app::{App, Message};
use crate::appearance::theme;
use crate::model::Status;

pub fn view(app: &App) -> Element<'_, Message> {
    let starting = app.status == Status::Starting;

    let name = text_input("display name", &app.nickname)
        .on_input(Message::NicknameChanged)
        .on_submit(Message::StartPressed)
        .style(theme::text_input::field)
        .padding(8);

    let start = button(text(if starting { "connecting…" } else { "start" }).font(theme::FONT_BOLD))
        .on_press_maybe((!starting).then_some(Message::StartPressed))
        .style(theme::button::primary)
        .padding([6, 14]);

    let error = match &app.status {
        Status::Failed(e) => Some(e.as_str()),
        _ => app.error.as_deref(),
    };
    let status = match (error, starting) {
        (Some(e), _) => text(e).style(theme::text::error),
        (None, true) => {
            text("Finding a relay so peers can reach you…").style(theme::text::secondary)
        }
        (None, false) => text(""),
    }
    .size(12);

    let form = column![
        text("iridium")
            .size(26)
            .font(theme::FONT_BOLD)
            .style(theme::text::primary),
        name,
        start,
        status,
    ]
    .spacing(12)
    .width(Length::Fixed(340.0));

    let about = button(text("about").size(12))
        .style(theme::button::secondary)
        .padding([3, 6])
        .on_press(Message::OpenAbout);

    container(column![
        center(form),
        container(about).align_right(Fill).padding(6)
    ])
    .style(theme::container::general)
    .width(Fill)
    .height(Fill)
    .into()
}
