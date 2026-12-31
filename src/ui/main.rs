//! A borderless sidebar listing rooms and a pane grid where each pane is a
//! room with a title bar, message list, member list and composer

use iced::widget::pane_grid::{self, Pane, PaneGrid};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::text::Span;
use iced::widget::{
    Space, button, column, container, rich_text, row, rule, scrollable, span, text, text_input,
    tooltip,
};
use iced::{Alignment, Element, Fill, Font, Length, Padding, font};
use iridium_protocol::{EndpointId, MessageId, RoomId};

use crate::app::{App, Message, PaneState, PromptKind, Suggestion};
use crate::composer::markdown::{self, Style};
use crate::model::{Author, Line, Room, short_id};
use crate::{appearance::theme, composer::mention};

const SIDEBAR_WIDTH: f32 = 190.0;
const MEMBER_LIST_WIDTH: f32 = 150.0;
/// Gap between panes and around the grid.
const GAP: f32 = 6.0;
/// Roughly one character of Iosevka Term at 13 px.
const CHAR: f32 = 7.0;

pub fn view<'a>(app: &'a App, me: &'a EndpointId) -> Element<'a, Message> {
    let grid = PaneGrid::new(&app.panes, |pane, state, _maximized| {
        pane_view(app, me, pane, state)
    })
    .on_click(Message::PaneClicked)
    .on_drag(Message::PaneDragged)
    .on_resize(6, Message::PaneResized)
    .spacing(GAP)
    .style(theme::pane_grid::primary);

    container(row![
        sidebar(app, me),
        container(grid).padding(Padding {
            top: GAP,
            right: GAP,
            bottom: GAP,
            left: 0.0,
        }),
    ])
    .style(theme::container::general)
    .width(Fill)
    .height(Fill)
    .into()
}

//
// Sidebar
//

fn sidebar<'a>(app: &'a App, me: &EndpointId) -> Element<'a, Message> {
    // Status dot and current nickname
    let header = row![
        text("●").size(9).style(theme::text::success),
        text(&app.nickname).font(theme::FONT_BOLD),
        Space::new().width(Fill),
        text(short_id(me)).size(11).style(theme::text::timestamp),
    ]
    .spacing(6)
    .align_y(Alignment::Center)
    .padding([6, 8]);

    let list = |private: bool| {
        app.rooms
            .iter()
            .filter(move |room| room.direct.is_some() == private)
            .map(|room| room_button(app, room))
    };
    let mut rooms = column(list(false)).spacing(1);
    if app.rooms.iter().any(|room| room.direct.is_some()) {
        let heading = text("private").size(11).style(theme::text::timestamp);
        rooms = rooms
            .push(container(heading).padding(Padding {
                top: 8.0,
                right: 6.0,
                bottom: 2.0,
                left: 6.0,
            }))
            .extend(list(true));
    }

    let mut col = column![
        header,
        scrollable(rooms)
            .direction(thin_scrollbar())
            .style(theme::scrollable::thin)
            .height(Fill),
        bottom_actions(app),
    ]
    .spacing(6);

    if let Some(err) = &app.error {
        col = col.push(
            row![
                text(err).size(12).style(theme::text::error).width(Fill),
                button(text("×").size(12))
                    .style(theme::button::secondary)
                    .padding([0, 4])
                    .on_press(Message::DismissError),
            ]
            .align_y(Alignment::Start),
        );
    }

    container(col)
        .padding(Padding {
            top: GAP,
            right: GAP,
            bottom: GAP,
            left: GAP,
        })
        .width(Length::Fixed(SIDEBAR_WIDTH))
        .height(Fill)
        .into()
}

/// One room or private conversation in the sidebar
fn room_button<'a>(app: &App, room: &Room) -> Element<'a, Message> {
    let open = app.is_visible(room.id);
    let focused = app.focused_room() == Some(room.id);
    // "@" when someone mentioned you, else a dot for plain unread
    let indicator: Element<'_, Message> = if room.highlights > 0 {
        text("@")
            .size(12)
            .font(theme::FONT_BOLD)
            .style(theme::text::highlight)
            .into()
    } else if room.unread > 0 {
        text("●").size(9).style(theme::text::unread).into()
    } else {
        Space::new().width(Length::Fixed(0.0)).into()
    };
    let label = row![
        container(indicator)
            .width(Length::Fixed(12.0))
            .align_x(Alignment::Center),
        text(room.title()).style(if room.unread > 0 {
            theme::text::primary
        } else {
            theme::text::secondary
        }),
    ]
    .align_y(Alignment::Center)
    .spacing(2);

    button(label)
        .width(Fill)
        .padding([3, 6])
        .style(theme::button::sidebar_buffer(open, focused))
        .on_press(Message::Select(room.id))
        .into()
}

/// "new room" / "join" buttons, or the inline form one of them opened.
fn bottom_actions(app: &App) -> Element<'_, Message> {
    let Some(prompt) = &app.prompt else {
        return row![
            button(text("+ new room").size(12))
                .style(theme::button::secondary)
                .padding([3, 6])
                .on_press(Message::OpenPrompt(PromptKind::NewRoom)),
            button(text("↳ join").size(12))
                .style(theme::button::secondary)
                .padding([3, 6])
                .on_press(Message::OpenPrompt(PromptKind::Join)),
            Space::new().width(Fill),
            button(text("about").size(12))
                .style(theme::button::secondary)
                .padding([3, 6])
                .on_press(Message::OpenAbout),
        ]
        .spacing(4)
        .into();
    };

    let (placeholder, action) = match prompt.kind {
        PromptKind::NewRoom => ("Room name", "create"),
        PromptKind::Join => ("Paste an invite", "join"),
    };

    column![
        text_input(placeholder, &prompt.value)
            .id(app.prompt_input.clone())
            .on_input(Message::PromptChanged)
            .on_submit(Message::SubmitPrompt)
            .style(theme::text_input::field)
            .size(12)
            .padding(6),
        row![
            button(text(action).size(12))
                .style(theme::button::secondary)
                .padding([3, 6])
                .on_press(Message::SubmitPrompt),
            button(text("cancel").size(12))
                .style(theme::button::secondary)
                .padding([3, 6])
                .on_press(Message::CancelPrompt),
        ]
        .spacing(4),
    ]
    .spacing(4)
    .into()
}

// ---------------------------------------------------------------------------
// Panes
// ---------------------------------------------------------------------------

fn pane_view<'a>(
    app: &'a App,
    me: &'a EndpointId,
    pane: Pane,
    state: &'a PaneState,
) -> pane_grid::Content<'a, Message> {
    let focused = pane == app.focus;
    let room = state.room.and_then(|id| app.room(&id));

    let (title, body): (String, Element<'a, Message>) = room.map_or_else(
        || {
            let hint = text("Select a room in the sidebar, or create one with \"+ new room\".")
                .style(theme::text::timestamp);
            ("empty".to_owned(), container(hint).center(Fill).into())
        },
        |room| {
            (
                title_text(room),
                room_body(app, me, room, state.show_members),
            )
        },
    );

    let title_bar = pane_grid::TitleBar::new(
        container(text(title).style(theme::text::secondary)).padding([0, 4]),
    )
    .controls(pane_grid::Controls::new(controls(pane, state, room)))
    .always_show_controls()
    .padding(6)
    .style(theme::container::title_bar);

    pane_grid::Content::new(body)
        .title_bar(title_bar)
        .style(theme::container::buffer(focused))
}

/// Formatted as "<room name> - <#> member(s)", or "<name> - private"
fn title_text(room: &Room) -> String {
    if room.direct.is_some() {
        let name = room.title();
        let waiting = if room.neighbors.is_empty() {
            format!(" · waiting for {name}")
        } else {
            String::new()
        };
        return format!("{name} - private{waiting}");
    }
    let count = room.members.len().saturating_add(1); // + me
    let members = if count == 1 { "member" } else { "members" };
    let waiting = if room.neighbors.is_empty() {
        " · waiting for peers"
    } else {
        ""
    };
    format!("{} - {count} {members}{waiting}", room.name)
}

fn controls<'a>(pane: Pane, state: &PaneState, room: Option<&Room>) -> Element<'a, Message> {
    let mut controls = row![].spacing(2).align_y(Alignment::Center);

    if let Some(room) = room {
        if room.direct.is_none() {
            controls = controls.push(control(
                "invite",
                "Copy an invite to this room",
                Message::Invite(room.id),
            ));
        }
        controls = controls
            .push(control(
                if state.show_members {
                    "nicks ▸"
                } else {
                    "nicks ◂"
                },
                "Toggle the member list",
                Message::ToggleMembers(pane),
            ))
            .push(control("leave", "Leave this room", Message::Leave(room.id)));
    }

    controls
        .push(control(
            "│",
            "Split side by side",
            Message::Split(pane, pane_grid::Axis::Vertical),
        ))
        .push(control(
            "─",
            "Split top and bottom",
            Message::Split(pane, pane_grid::Axis::Horizontal),
        ))
        .push(control("×", "Close pane", Message::ClosePane(pane)))
        .into()
}

fn control<'a>(label: &'a str, tip: &'a str, on_press: Message) -> Element<'a, Message> {
    tooltip(
        button(text(label).size(12))
            .style(theme::button::secondary)
            .padding([2, 6])
            .on_press(on_press),
        container(text(tip).size(12).style(theme::text::primary))
            .padding([4, 8])
            .style(theme::container::general),
        tooltip::Position::Bottom,
    )
    .into()
}

fn room_body<'a>(
    app: &'a App,
    me: &'a EndpointId,
    room: &'a Room,
    show_members: bool,
) -> Element<'a, Message> {
    let lines = room
        .lines
        .iter()
        .fold(column![].spacing(2).padding([6, 10]), |col, line| {
            col.push(line_view(app, me, room, line))
        });
    let messages = scrollable(lines)
        .direction(thin_scrollbar())
        .style(theme::scrollable::thin)
        .anchor_bottom()
        .width(Fill)
        .height(Fill);

    let mut middle = row![messages].height(Fill);
    if show_members {
        middle = middle
            .push(rule::vertical(1).style(theme::rule::separator))
            .push(member_list(app, me, room));
    }

    let composer = container(
        text_input(&format!("Message {}", room.title()), &room.draft)
            .id(room.composer.clone())
            .on_input(move |v| Message::DraftChanged(room.id, v))
            .on_submit(Message::Send(room.id))
            .style(theme::text_input::composer)
            .padding([8, 10]),
    )
    .style(theme::container::input_bar)
    .width(Fill);

    // The topic, the invite strip and the autocomplete list come and go. Each lives in a
    // slot whose outer widget is always a `container`, so iced's widget tree
    // keeps the same shape and the composer below keeps keyboard focus.
    // (Inserting them directly, or swapping a `Space` for them, drops focus:
    // confirmed by typing into the running app.)
    let topic = slot((!room.topic.is_empty()).then(|| topic_strip(&room.topic)));
    let invite = slot(
        room.invite
            .as_deref()
            .map(|invite| invite_strip(room, invite)),
    );
    let suggestions = app.suggestions(room.id);
    let completion =
        slot((!suggestions.is_empty()).then(|| completion_list(app, room, suggestions)));
    column![topic, invite, middle, completion, composer].into()
}

/// A place in the layout for something that is sometimes shown.
fn slot(content: Option<Element<'_, Message>>) -> Element<'_, Message> {
    container(content.unwrap_or_else(|| Space::new().width(0).height(0).into())).into()
}

/// The autocomplete list above the composer: members, emoji or commands.
fn completion_list<'a>(
    app: &'a App,
    room: &'a Room,
    suggestions: Vec<Suggestion>,
) -> Element<'a, Message> {
    let selected = app
        .completion
        .selected
        .min(suggestions.len().saturating_sub(1));
    let width = if matches!(suggestions.first(), Some(Suggestion::Command(_))) {
        480.0
    } else {
        300.0
    };

    let rows =
        suggestions
            .into_iter()
            .enumerate()
            .fold(column![].spacing(1), |col, (i, suggestion)| {
                let entry: Element<'a, Message> = match suggestion {
                    Suggestion::Member { id, name } => row![
                        text(name).style(theme::text::nickname(theme::nick_color(id.as_bytes()))),
                        Space::new().width(Fill),
                        text(short_id(&id)).size(11).style(theme::text::timestamp),
                    ]
                    .align_y(Alignment::Center)
                    .into(),
                    Suggestion::Emoji { shortcode, emoji } => row![
                        // Naming the emoji font skips searching every system
                        // font for one that has the glyph.
                        text(emoji)
                            .font(theme::EMOJI_FONT)
                            .width(Length::Fixed(22.0)),
                        text(format!(":{shortcode}:")).style(theme::text::secondary),
                    ]
                    .align_y(Alignment::Center)
                    .into(),
                    Suggestion::Command(spec) => row![
                        text(spec.usage()).style(theme::text::primary),
                        Space::new().width(Fill),
                        text(spec.help).size(11).style(theme::text::timestamp),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center)
                    .into(),
                };
                col.push(
                    button(entry)
                        .width(Fill)
                        .padding([3, 8])
                        .style(theme::button::suggestion(i == selected))
                        .on_press(Message::PickSuggestion(room.id, i)),
                )
            });

    let hint = text("tab/enter pick · ↑↓ move · esc close")
        .size(11)
        .style(theme::text::timestamp);

    container(
        container(column![rows, container(hint).padding([2, 8])].spacing(2))
            .padding(4)
            .width(Length::Fixed(width))
            .style(theme::container::suggestions),
    )
    .padding(Padding {
        top: 0.0,
        right: 10.0,
        bottom: 6.0,
        left: 10.0,
    })
    .into()
}

/// The room's subject line, above the messages
fn topic_strip(topic: &str) -> Element<'_, Message> {
    container(text(topic).size(12).style(theme::text::secondary))
        .padding(Padding {
            top: 6.0,
            right: 10.0,
            bottom: 0.0,
            left: 10.0,
        })
        .width(Fill)
        .into()
}

/// The last invite, in a read-only field so it can be selected and copied.
fn invite_strip<'a>(room: &'a Room, invite: &'a str) -> Element<'a, Message> {
    container(
        row![
            text("invite").size(12).style(theme::text::server),
            text_input("", invite)
                .size(12)
                .padding(4)
                .style(theme::text_input::field),
            button(text("×").size(12))
                .style(theme::button::secondary)
                .padding([2, 6])
                .on_press(Message::DismissInvite(room.id)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([6, 10])
    .into()
}

/// `HH:MM nick message`, with wrapped lines hanging under the message text.
/// Actions read `HH:MM * nick waves`.
fn line_view<'a>(
    app: &'a App,
    me: &EndpointId,
    room: &'a Room,
    line: &'a Line,
) -> Element<'a, Message> {
    let time = text(line.at.format("%R").to_string()).style(theme::text::timestamp);
    let author = match line.author {
        Author::Me => Some((app.nickname.clone(), theme::nick_color(me.as_bytes()))),
        Author::Peer(id) => Some((room.name_of(&id), theme::nick_color(id.as_bytes()))),
        Author::Event | Author::System => None,
    };

    if let Some((nick, color)) = author {
        let nick = text(nick).style(theme::text::nickname(color));
        let body = body_view(app, me, room, line);
        let row = if line.action {
            row![
                time,
                text("*").style(theme::text::nickname(color)),
                nick,
                body
            ]
        } else {
            row![time, nick, body]
        }
        .spacing(CHAR);
        if line.highlight {
            container(row)
                .width(Fill)
                .style(theme::container::highlight)
                .into()
        } else {
            row.into()
        }
    } else {
        let style = if line.author == Author::Event {
            theme::text::server
        } else {
            theme::text::secondary
        };
        row![time, text(&line.text).style(style).width(Fill)]
            .spacing(CHAR)
            .into()
    }
}

/// Clicking a hidden spoiler reveals it: (room, message ID, spoiler number).
type SpoilerLink = (RoomId, MessageId, usize);

/// Message text with markdown styling, `@mentions` in the mentioned member's
/// colour (bold when it's you), and click-to-reveal spoilers.
fn body_view<'a>(
    app: &'a App,
    me: &EndpointId,
    room: &'a Room,
    line: &'a Line,
) -> Element<'a, Message> {
    let body = line.text.as_str();

    let names: Vec<(EndpointId, String)> = line
        .mentions
        .iter()
        .map(|id| {
            let name = if id == me {
                app.nickname.clone()
            } else {
                room.name_of(id)
            };
            (*id, name)
        })
        .collect();
    let candidates: Vec<(EndpointId, &str)> = names
        .iter()
        .map(|(id, name)| (*id, name.as_str()))
        .collect();
    let mentions = if candidates.is_empty() {
        Vec::new()
    } else {
        mention::find(body, &candidates)
    };

    let mut spans: Vec<Span<'a, SpoilerLink>> = Vec::new();
    for segment in markdown::parse(body) {
        for (range, mentioned) in split_by_mentions(segment.range, &mentions) {
            if let Some(slice) = body.get(range) {
                let spoiler = segment.style.spoiler.map(|n| {
                    let hidden = !room.revealed.contains(&(line.id, n));
                    (hidden, (room.id, line.id, n))
                });
                spans.push(styled_span(slice, segment.style, mentioned, me, spoiler));
            }
        }
    }

    rich_text(spans)
        .on_link_click(|(room, id, spoiler)| Message::RevealSpoiler(room, id, spoiler))
        .width(Fill)
        .into()
}

fn styled_span<'a>(
    slice: &'a str,
    style: Style,
    mentioned: Option<EndpointId>,
    me: &EndpointId,
    spoiler: Option<(bool, SpoilerLink)>,
) -> Span<'a, SpoilerLink> {
    let bold = style.bold || mentioned.as_ref() == Some(me);
    let font = Font {
        weight: if bold {
            font::Weight::Bold
        } else {
            font::Weight::Normal
        },
        style: if style.italic {
            font::Style::Italic
        } else {
            font::Style::Normal
        },
        ..theme::FONT
    };
    let color = match mentioned {
        Some(id) => theme::nick_color(id.as_bytes()),
        None if style.code => theme::CODE,
        None => theme::TEXT,
    };

    let mut span = span(slice)
        .font(font)
        .color(color)
        .underline(style.underline)
        .strikethrough(style.strike);
    if style.code {
        span = span.background(theme::CODE_BG);
    }
    match spoiler {
        // Hidden: a solid block, clickable.
        Some((true, link)) => span
            .color(theme::SPOILER)
            .background(theme::SPOILER)
            .link(link),
        Some((false, _)) => span.background(theme::SPOILER_REVEALED_BG),
        None => span,
    }
}

/// Cut a markdown segment where @-mentions start and end.
fn split_by_mentions(
    range: std::ops::Range<usize>,
    mentions: &[mention::Found],
) -> Vec<(std::ops::Range<usize>, Option<EndpointId>)> {
    let mut out = Vec::new();
    let mut pos = range.start;
    for found in mentions {
        let start = found.range.start.max(range.start);
        let end = found.range.end.min(range.end);
        if start >= end {
            continue;
        }
        if pos < start {
            out.push((pos..start, None));
        }
        out.push((start..end, Some(found.id)));
        pos = end;
    }
    if pos < range.end {
        out.push((pos..range.end, None));
    }
    out
}

fn member_list<'a>(app: &'a App, me: &EndpointId, room: &'a Room) -> Element<'a, Message> {
    let entry = |id: &EndpointId, name: &str| {
        // IRC's mark for who is in charge
        let mark = if room.founder == Some(*id) { "@" } else { "" };
        text(format!("{mark}{name}")).style(theme::text::nickname(theme::nick_color(id.as_bytes())))
    };
    let names = room.sorted_members().into_iter().fold(
        column![entry(me, &app.nickname)].spacing(2),
        |col, (id, name)| col.push(entry(&id, name)),
    );

    container(
        scrollable(names)
            .direction(thin_scrollbar())
            .style(theme::scrollable::thin)
            .height(Fill),
    )
    .padding([6, 10])
    .width(Length::Fixed(MEMBER_LIST_WIDTH))
    .height(Fill)
    .into()
}

fn thin_scrollbar() -> Direction {
    Direction::Vertical(Scrollbar::new().width(4).scroller_width(4))
}
