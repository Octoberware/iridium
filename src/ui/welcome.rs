use iced::widget::{button, center, column, container, text, text_input};
use iced::{Element, Length};

use crate::app::{App, Message};
use crate::model::Status;

pub fn view(app: &App) -> Element<'_, Message> {
    let starting = app.status == Status::Starting;

    let name = text_input("Display name", &app.nickname)
        .on_input(Message::NicknameChanged)
        .on_submit(Message::StartPressed)
        .padding(10);

    let start = button(text(if starting { "Connecting…" } else { "Start" }))
        .on_press_maybe((!starting).then_some(Message::StartPressed))
        .padding([8, 16]);

    let status = match (&app.status, &app.error) {
        (Status::Failed(e), _) => text(e.clone()).style(text::danger),
        (_, Some(e)) => text(e.clone()).style(text::danger),
        (Status::Starting, _) => {
            text("Finding a relay so peers can reach you…").style(text::secondary)
        }
        _ => text(""),
    }
    .size(14);

    let form = column![
        text("Private rooms").size(30),
        text("Chat directly with the people you invite. There is no server keeping your messages.")
            .style(text::secondary)
            .size(14),
        name,
        start,
        status,
    ]
    .spacing(14)
    .width(Length::Fixed(380.0));

    center(container(form).padding(24)).into()
}
