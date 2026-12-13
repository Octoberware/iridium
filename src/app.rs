//! Application state + the Elm-style update/view loop.

use chrono::{DateTime, Local};
use futures::channel::mpsc;
use iced::{Element, Subscription, Task, Theme};

use crate::model::{Author, Room, Status};
use crate::net::{self, RoomId};
use crate::ui;

#[derive(Debug, Clone)]
pub enum Message {
    // Welcome screen
    NicknameChanged(String),
    StartPressed,

    // Sidebar
    NewRoomChanged(String),
    CreateRoom,
    TicketChanged(String),
    JoinRoom,
    Select(RoomId),

    // Room pane
    DraftChanged(String),
    Send,
    Invite(RoomId),
    Leave(RoomId),
    DismissError,

    // From the network worker
    Net(net::Event),
}

#[derive(Default)]
pub struct App {
    pub nickname: String,
    pub status: Status,

    pub new_room_input: String,
    pub ticket_input: String,
    pub draft: String,

    /// In the order they were opened.
    pub rooms: Vec<Room>,
    pub selected: Option<RoomId>,
    pub error: Option<String>,

    /// Channel into the network worker; `None` until it reports `Ready`.
    commands: Option<mpsc::Sender<net::Command>>,
}

impl App {
    pub fn new() -> (Self, Task<Message>) {
        (Self::default(), Task::none())
    }

    pub fn theme(&self) -> Theme {
        Theme::TokyoNight
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::run(net::worker).map(Message::Net)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NicknameChanged(v) => self.nickname = v.chars().take(32).collect(),
            Message::StartPressed => {
                let nickname = self.nickname.trim().to_owned();
                if nickname.is_empty() {
                    self.error = Some("Pick a display name first".into());
                } else {
                    self.error = None;
                    self.status = Status::Starting;
                    self.send(net::Command::Start { nickname });
                }
            }

            Message::NewRoomChanged(v) => self.new_room_input = v,
            Message::CreateRoom => {
                let name = self.new_room_input.trim().to_owned();
                if !name.is_empty() {
                    self.send(net::Command::CreateRoom { name });
                    self.new_room_input.clear();
                }
            }
            Message::TicketChanged(v) => self.ticket_input = v,
            Message::JoinRoom => {
                let ticket = self.ticket_input.trim().to_owned();
                if !ticket.is_empty() {
                    self.send(net::Command::JoinRoom { ticket });
                    self.ticket_input.clear();
                }
            }
            Message::Select(id) => {
                self.selected = Some(id);
                if let Some(room) = self.room_mut(&id) {
                    room.unread = 0;
                }
            }

            Message::DraftChanged(v) => self.draft = v,
            Message::Send => {
                let text = self.draft.trim().to_owned();
                if let (Some(room), false) = (self.selected, text.is_empty()) {
                    if text.len() > net::MAX_TEXT_BYTES {
                        self.error = Some("That message is too long".into());
                    } else {
                        self.send(net::Command::Send {
                            room,
                            text: text.clone(),
                        });
                        if let Some(r) = self.room_mut(&room) {
                            r.push(Author::Me, text, Local::now());
                        }
                        self.draft.clear();
                    }
                }
            }
            Message::Invite(room) => self.send(net::Command::Invite { room }),
            Message::Leave(room) => self.send(net::Command::Leave { room }),
            Message::DismissError => self.error = None,

            Message::Net(event) => return self.on_net_event(event),
        }
        Task::none()
    }

    fn on_net_event(&mut self, event: net::Event) -> Task<Message> {
        use net::Event as E;
        match event {
            E::Ready(tx) => self.commands = Some(tx),
            E::Started { id } => self.status = Status::Online { id },
            E::Error(e) => {
                if self.status == Status::Starting {
                    self.status = Status::Failed(e);
                } else {
                    self.error = Some(e);
                }
            }

            E::RoomOpened { room, name } => {
                let mut r = Room::new(room, name.clone());
                r.system(format!(
                    "You're in \"{name}\". Messages are end-to-end encrypted and stored only on members' devices."
                ));
                r.system("Click Invite to copy a ticket for someone else to join.");
                self.rooms.push(r);
                self.selected = Some(room);
            }
            E::RoomClosed(room) => {
                self.rooms.retain(|r| r.id != room);
                if self.selected == Some(room) {
                    self.selected = self.rooms.first().map(|r| r.id);
                }
            }
            E::Invite { room, ticket } => {
                if let Some(r) = self.room_mut(&room) {
                    r.invite = Some(ticket.clone());
                    r.system(
                        "Invite copied to clipboard. Anyone who has it can read this room, so share it privately.",
                    );
                }
                return iced::clipboard::write(ticket);
            }

            E::Message {
                room,
                from,
                text,
                sent_at,
            } => {
                let selected = self.selected == Some(room);
                if let Some(r) = self.room_mut(&room) {
                    r.push(Author::Peer(from), text, DateTime::<Local>::from(sent_at));
                    if !selected {
                        r.unread += 1;
                    }
                }
            }
            E::Member { room, id, name } => {
                if let Some(r) = self.room_mut(&room) {
                    match r.members.insert(id, name.clone()) {
                        None => r.system(format!("{name} is here")),
                        Some(old) if old != name => r.system(format!("{old} is now {name}")),
                        Some(_) => {}
                    }
                }
            }
            E::MemberLeft { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    let name = r.name_of(&id);
                    r.members.remove(&id);
                    r.system(format!("{name} left"));
                }
            }
            E::NeighborUp { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    r.neighbors.insert(id);
                }
            }
            E::NeighborDown { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    r.neighbors.remove(&id);
                }
            }
        }
        Task::none()
    }

    fn send(&mut self, cmd: net::Command) {
        match self.commands.as_mut() {
            Some(tx) => {
                if let Err(e) = tx.try_send(cmd) {
                    self.error = Some(format!("Network worker unavailable: {e}"));
                }
            }
            None => self.error = Some("Network worker not ready yet".into()),
        }
    }

    pub fn room(&self, id: &RoomId) -> Option<&Room> {
        self.rooms.iter().find(|r| r.id == *id)
    }

    fn room_mut(&mut self, id: &RoomId) -> Option<&mut Room> {
        self.rooms.iter_mut().find(|r| r.id == *id)
    }

    pub fn view(&self) -> Element<'_, Message> {
        match &self.status {
            Status::Online { id } => ui::main::view(self, id),
            _ => ui::welcome::view(self),
        }
    }
}
