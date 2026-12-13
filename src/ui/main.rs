use iced::widget::{
    button, column, container, rich_text, row, rule, scrollable, span, text, text_input,
};
use iced::{Alignment, Element, Fill, Font, Length, font};
use iroh::EndpointId;

use crate::app::{App, Message};
use crate::model::{Author, Line, Room, short_id};

pub fn view<'a>(app: &'a App, me: &EndpointId) -> Element<'a, Message> {
    let pane = match app.selected.and_then(|id| app.room(&id)) {
        Some(room) => room_view(app, room),
        None => {
            container(text("Create a room, or paste an invite to join one.").style(text::secondary))
                .center(Fill)
                .into()
        }
    };
    row![sidebar(app, me), pane].height(Fill).into()
}

fn sidebar<'a>(app: &'a App, me: &EndpointId) -> Element<'a, Message> {
    let identity = column![
        text(&app.nickname).size(18),
        text(format!("id {}", short_id(me)))
            .size(12)
            .style(text::secondary),
    ]
    .spacing(2);

    let rooms = app.rooms.iter().fold(column![].spacing(2), |col, room| {
        let selected = app.selected == Some(room.id);
        let label = if room.unread > 0 {
            format!("{}  ({})", room.name, room.unread)
        } else {
            room.name.clone()
        };
        col.push(
            button(text(label).size(14))
                .width(Fill)
                .style(if selected {
                    button::primary
                } else {
                    button::text
                })
                .on_press(Message::Select(room.id)),
        )
    });

    let create = column![
        text("New room").size(13).style(text::secondary),
        row![
            text_input("Room name", &app.new_room_input)
                .on_input(Message::NewRoomChanged)
                .on_submit(Message::CreateRoom)
                .padding(8),
            button(text("Create"))
                .on_press(Message::CreateRoom)
                .padding([8, 12]),
        ]
        .spacing(6),
    ]
    .spacing(4);

    let join = column![
        text("Join with an invite").size(13).style(text::secondary),
        row![
            text_input("chat…", &app.ticket_input)
                .on_input(Message::TicketChanged)
                .on_submit(Message::JoinRoom)
                .padding(8),
            button(text("Join"))
                .on_press(Message::JoinRoom)
                .padding([8, 12]),
        ]
        .spacing(6),
    ]
    .spacing(4);

    let mut col = column![
        identity,
        rule::horizontal(1),
        scrollable(rooms).height(Fill),
        create,
        join
    ]
    .spacing(12);

    if let Some(err) = &app.error {
        col = col.push(
            row![
                text(err).size(13).style(text::danger).width(Fill),
                button(text("×").size(13))
                    .style(button::text)
                    .on_press(Message::DismissError),
            ]
            .align_y(Alignment::Center),
        );
    }

    container(col)
        .padding(12)
        .width(Length::Fixed(270.0))
        .height(Fill)
        .style(container::rounded_box)
        .into()
}

fn room_view<'a>(app: &'a App, room: &'a Room) -> Element<'a, Message> {
    let peers = match room.neighbors.len() {
        0 => "waiting for peers".to_owned(),
        1 => "1 peer connected".to_owned(),
        n => format!("{n} peers connected"),
    };

    let header = row![
        column![
            text(&room.name).size(20),
            text(peers).size(12).style(text::secondary)
        ]
        .width(Fill),
        button(text("Invite"))
            .on_press(Message::Invite(room.id))
            .padding([6, 12]),
        button(text("Leave"))
            .style(button::secondary)
            .on_press(Message::Leave(room.id))
            .padding([6, 12]),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let lines = room.lines.iter().fold(column![].spacing(4), |col, line| {
        col.push(line_view(app, room, line))
    });

    let composer = row![
        text_input("Message", &app.draft)
            .on_input(Message::DraftChanged)
            .on_submit(Message::Send)
            .padding(10),
        button(text("Send"))
            .on_press(Message::Send)
            .padding([10, 16]),
    ]
    .spacing(8);

    let mut col = column![header];
    if let Some(invite) = &room.invite {
        // Read-only (no on_input) but selectable, for copying by hand.
        col = col.push(text_input("", invite).size(12).padding(6));
    }
    col.push(scrollable(lines).height(Fill).width(Fill).anchor_bottom())
        .push(composer)
        .spacing(10)
        .padding(12)
        .width(Fill)
        .into()
}

fn line_view<'a>(app: &'a App, room: &'a Room, line: &'a Line) -> Element<'a, Message> {
    let time = line.at.format("%H:%M").to_string();
    let bold = Font {
        weight: font::Weight::Bold,
        ..Font::DEFAULT
    };

    let content: Element<'a, Message> = match line.author {
        Author::System => text(&line.text).size(13).style(text::secondary).into(),
        Author::Me => named(app.nickname.clone(), &line.text, bold),
        Author::Peer(id) => named(room.name_of(&id), &line.text, bold),
    };

    row![
        text(time)
            .size(12)
            .style(text::secondary)
            .width(Length::Fixed(42.0)),
        content
    ]
    .spacing(6)
    .align_y(Alignment::Start)
    .into()
}

/// "**name** text" as one wrapped paragraph.
fn named<'a>(name: String, body: &'a str, bold: Font) -> Element<'a, Message> {
    rich_text::<(), _, _, _>([span(format!("{name} ")).font(bold), span(body)])
        .size(15)
        .into()
}
