//! Application state and the Elm-style update and view loop

use chrono::{DateTime, Local};
use futures::channel::mpsc;
use iced::keyboard::{self, key};
use iced::widget::pane_grid::{self, Pane};
use iced::widget::{self, operation};
use iced::{Element, Subscription, Task, Theme, event, window};
use iroh::EndpointId;

use crate::composer::command::{self, Command, Parsed};
use crate::model::{Author, Line, Room, Status};
use crate::net::{self, RoomId};
use crate::protocol::MessageId;
use crate::store::ChatMessage;
use crate::{
    appearance::theme,
    composer::{emoji, mention},
    ui,
};

#[derive(Debug, Clone)]
pub enum Message {
    // Welcome screen
    NicknameChanged(String),
    StartPressed,

    // Sidebar
    Select(RoomId),
    OpenPrompt(PromptKind),
    PromptChanged(String),
    SubmitPrompt,
    CancelPrompt,
    DismissError,

    // Panes
    PaneClicked(Pane),
    PaneDragged(pane_grid::DragEvent),
    PaneResized(pane_grid::ResizeEvent),
    Split(Pane, pane_grid::Axis),
    ClosePane(Pane),
    ToggleMembers(Pane),

    // A room shown in a pane
    DraftChanged(RoomId, String),
    Send(RoomId),
    /// A suggestion in the autocomplete list was clicked.
    PickSuggestion(RoomId, usize),
    /// Keys that drive the autocomplete list.
    CompletionKey(CompletionKey),
    /// A spoiler was clicked: (room, message ID, spoiler number).
    RevealSpoiler(RoomId, MessageId, usize),
    Invite(RoomId),
    DismissInvite(RoomId),
    Leave(RoomId),

    // From the network worker
    Net(net::Event),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKey {
    /// Tab: complete the selected suggestion
    Complete,
    Next,
    Previous,
    /// Escape: hide the list until the draft changes
    Dismiss,
}

/// One row of the autocomplete list above the composer
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suggestion {
    /// `@name`
    Member { id: EndpointId, name: String },
    /// `:shortcode`
    Emoji {
        shortcode: &'static str,
        emoji: &'static str,
    },
    /// `/command`
    Command(&'static command::Spec),
}

/// State of the autocomplete list (members, emoji, commands). It belongs to
/// the room whose composer was edited last
#[derive(Debug, Clone, Default)]
pub struct CompletionState {
    pub room: Option<RoomId>,
    pub selected: usize,
    pub dismissed: bool,
    /// Computed once per update
    items: Vec<Suggestion>,
}

/// What a pane shows.
#[derive(Debug, Clone)]
pub struct PaneState {
    pub room: Option<RoomId>,
    pub show_members: bool,
}

impl PaneState {
    const fn empty() -> Self {
        Self {
            room: None,
            show_members: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    NewRoom,
    Join,
}

/// The small inline form at the bottom of the sidebar
#[derive(Debug, Clone)]
pub struct Prompt {
    pub kind: PromptKind,
    pub value: String,
}

pub struct App {
    pub nickname: String,
    pub status: Status,

    /// In the order they were opened
    pub rooms: Vec<Room>,
    pub panes: pane_grid::State<PaneState>,
    pub focus: Pane,
    pub prompt: Option<Prompt>,
    /// The sidebar form's text field, focused when the form opens
    pub prompt_input: widget::Id,
    pub error: Option<String>,
    pub completion: CompletionState,

    /// Channel into the network worker; `None` until it reports `Ready`
    commands: Option<mpsc::Sender<net::Command>>,
}

pub fn theme(_: &App) -> Theme {
    theme::theme()
}

pub fn subscription(_: &App) -> Subscription<Message> {
    Subscription::batch([
        Subscription::run(net::worker).map(Message::Net),
        event::listen_with(completion_keys),
    ])
}

/// Tab / Shift+Tab / arrows / Escape for the autocomplete list. The composer
/// doesn't use Tab or the up/down arrows; it does capture Escape (to
/// unfocus), so that one is taken whether captured or not.
fn completion_keys(event: iced::Event, status: event::Status, _: window::Id) -> Option<Message> {
    let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    let ignored = status == event::Status::Ignored;
    let action = match key.as_ref() {
        keyboard::Key::Named(key::Named::Tab) if ignored && modifiers.shift() => {
            CompletionKey::Previous
        }
        keyboard::Key::Named(key::Named::Tab) if ignored => CompletionKey::Complete,
        keyboard::Key::Named(key::Named::ArrowDown) if ignored => CompletionKey::Next,
        keyboard::Key::Named(key::Named::ArrowUp) if ignored => CompletionKey::Previous,
        keyboard::Key::Named(key::Named::Escape) => CompletionKey::Dismiss,
        _ => return None,
    };
    Some(Message::CompletionKey(action))
}

impl App {
    pub fn new() -> (Self, Task<Message>) {
        let (panes, focus) = pane_grid::State::new(PaneState::empty());
        let app = Self {
            nickname: String::new(),
            status: Status::default(),
            rooms: Vec::new(),
            panes,
            focus,
            prompt: None,
            prompt_input: widget::Id::unique(),
            error: None,
            completion: CompletionState::default(),
            commands: None,
        };
        (app, Task::none())
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        self.refresh_suggestions();
        task
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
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

            Message::Select(room) => {
                self.show_room(room);
                return self.focus_composer(room);
            }
            Message::OpenPrompt(kind) => {
                self.prompt = Some(Prompt {
                    kind,
                    value: String::new(),
                });
                return operation::focus(self.prompt_input.clone());
            }
            Message::PromptChanged(v) => {
                if let Some(prompt) = &mut self.prompt {
                    prompt.value = v;
                }
            }
            Message::SubmitPrompt => self.submit_prompt(),
            Message::CancelPrompt => self.prompt = None,
            Message::DismissError => self.error = None,

            Message::PaneClicked(pane) => {
                self.focus_pane(pane);
                if let Some(room) = self.focused_room() {
                    return self.focus_composer(room);
                }
            }
            Message::PaneDragged(pane_grid::DragEvent::Dropped { pane, target }) => {
                self.panes.drop(pane, target);
            }
            Message::PaneDragged(_) => {}
            Message::PaneResized(pane_grid::ResizeEvent { split, ratio }) => {
                self.panes.resize(split, ratio);
            }
            Message::Split(pane, axis) => {
                if let Some((new_pane, _)) = self.panes.split(axis, pane, PaneState::empty()) {
                    self.focus = new_pane;
                }
            }
            Message::ClosePane(pane) => {
                if self.panes.len() > 1 {
                    if let Some((_, sibling)) = self.panes.close(pane)
                        && self.focus == pane
                    {
                        self.focus = sibling;
                    }
                } else if let Some(state) = self.panes.get_mut(pane) {
                    state.room = None;
                }
            }
            Message::ToggleMembers(pane) => {
                if let Some(state) = self.panes.get_mut(pane) {
                    state.show_members = !state.show_members;
                }
            }

            Message::DraftChanged(room, v) => {
                if let Some(r) = self.room_mut(&room) {
                    r.draft = v;
                }
                self.completion = CompletionState {
                    room: Some(room),
                    ..CompletionState::default()
                };
            }
            Message::Send(room) => return self.on_enter(room),
            Message::PickSuggestion(room, index) => {
                if let Some(suggestion) = self.suggestions(room).into_iter().nth(index) {
                    return self.complete(room, suggestion);
                }
            }
            Message::CompletionKey(action) => return self.on_completion_key(action),
            Message::RevealSpoiler(room, id, spoiler) => {
                if let Some(r) = self.room_mut(&room) {
                    r.revealed.insert((id, spoiler));
                }
            }
            Message::Invite(room) => self.send(net::Command::Invite { room }),
            Message::DismissInvite(room) => {
                if let Some(r) = self.room_mut(&room) {
                    r.invite = None;
                }
            }
            Message::Leave(room) => self.send(net::Command::Leave { room }),

            Message::Net(event) => return self.on_net_event(event),
        }
        Task::none()
    }

    fn submit_prompt(&mut self) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let value = prompt.value.trim().to_owned();
        if value.is_empty() {
            return;
        }
        match prompt.kind {
            PromptKind::NewRoom => self.send(net::Command::CreateRoom { name: value }),
            PromptKind::Join => self.send(net::Command::JoinRoom { ticket: value }),
        }
    }

    /// Enter picks the highlighted suggestion while the list is open, except
    /// for a command that's already fully typed; otherwise it sends
    fn on_enter(&mut self, room: RoomId) -> Task<Message> {
        if let Some(suggestion) = self.selected_suggestion(room)
            && !self.is_typed_command(room, &suggestion)
        {
            return self.complete(room, suggestion);
        }
        self.send_draft(room)
    }

    /// Enter in the composer: run a /command or send a message
    fn send_draft(&mut self, room: RoomId) -> Task<Message> {
        let Some(input) = self.room(&room).map(|r| r.draft.trim().to_owned()) else {
            return Task::none();
        };
        if input.is_empty() {
            return Task::none();
        }
        match command::parse(&input) {
            Parsed::NotACommand => {
                self.clear_draft(room);
                self.send_text(room, &input, false);
                Task::none()
            }
            Parsed::Command(cmd) => {
                self.clear_draft(room);
                self.run_command(room, cmd)
            }
            Parsed::Error(e) => {
                // Keep the draft so it can be fixed.
                if let Some(r) = self.room_mut(&room) {
                    r.system(e);
                }
                Task::none()
            }
        }
    }

    fn clear_draft(&mut self, room: RoomId) {
        if let Some(r) = self.room_mut(&room) {
            r.draft.clear();
        }
    }

    /// Send a chat message (or `/me` action): expand :shortcodes:, resolve
    /// @mentions, echo it locally
    fn send_text(&mut self, room: RoomId, text: &str, action: bool) {
        let text = emoji::replace_shortcodes(text);
        if text.trim().is_empty() {
            return;
        }
        if text.len() > net::MAX_TEXT_BYTES {
            self.error = Some("That message is too long".into());
            return;
        }
        let Some(r) = self.room_mut(&room) else {
            return;
        };
        // Explicit picks first, so they win over members with the same name.
        let candidates: Vec<(EndpointId, &str)> = r
            .picked
            .iter()
            .map(|(id, name)| (*id, name.as_str()))
            .chain(r.members.iter().map(|(id, name)| (*id, name.as_str())))
            .collect();
        let mentions = mention::resolve(&text, &candidates);

        let id = MessageId::random();
        r.push_line(Line {
            id,
            author: Author::Me,
            text: text.clone(),
            at: Local::now(),
            mentions: mentions.clone(),
            highlight: false,
            action,
        });
        r.picked.clear();
        self.send(net::Command::Send {
            room,
            id,
            text,
            mentions,
            action,
        });
    }

    fn run_command(&mut self, room: RoomId, cmd: Command) -> Task<Message> {
        match cmd {
            Command::Help => {
                if let Some(r) = self.room_mut(&room) {
                    for spec in command::COMMANDS {
                        r.system(format!("{:<22} {}", spec.usage(), spec.help));
                    }
                    r.system(
                        "Formatting: *italic* **bold** ***both*** _underline_ ~~strike~~ `code` ||spoiler||  \\* for a literal *",
                    );
                    r.system("Emoji: type :name: (e.g. :tada:), or :ta… and pick from the list.");
                }
            }
            Command::Say(text) => self.send_text(room, &text, false),
            Command::Me(text) => self.send_text(room, &text, true),
            Command::Nick(name) => {
                let name: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
                let name = name.trim().to_owned();
                if name.is_empty() {
                    return Task::none();
                }
                self.nickname.clone_from(&name);
                for r in &mut self.rooms {
                    r.system(format!("You are now known as {name}"));
                }
                self.send(net::Command::SetNickname(name));
            }
            Command::Invite => self.send(net::Command::Invite { room }),
            Command::Clear => {
                if let Some(r) = self.room_mut(&room) {
                    r.lines.clear();
                    r.revealed.clear();
                    r.system("Cleared on this device. Other members still have their copies.");
                }
                self.send(net::Command::Clear { room });
            }
            Command::Create(name) => self.send(net::Command::CreateRoom { name }),
            Command::Join(ticket) => self.send(net::Command::JoinRoom { ticket }),
            Command::Leave => self.send(net::Command::Leave { room }),
        }
        Task::none()
    }

    // ---- autocomplete --------------------------------------------------

    /// What the autocomplete list shows for `room`'s draft: commands while
    /// typing `/name`, members after `@`, emoji after `:xx`.
    pub fn suggestions(&self, room: RoomId) -> Vec<Suggestion> {
        if self.completion.room != Some(room) || self.completion.dismissed {
            return Vec::new();
        }
        self.completion.items.clone()
    }

    /// Recompute the list for the room being typed in. Runs after every
    /// update, so the view only reads the cached result.
    fn refresh_suggestions(&mut self) {
        self.completion.items = match self.completion.room {
            Some(room) if !self.completion.dismissed => self.compute_suggestions(room),
            _ => Vec::new(),
        };
    }

    fn compute_suggestions(&self, room: RoomId) -> Vec<Suggestion> {
        let Some(r) = self.room(&room) else {
            return Vec::new();
        };
        let draft = r.draft.as_str();

        if let Some(query) = command::active_query(draft) {
            return command::suggestions(query)
                .into_iter()
                .map(Suggestion::Command)
                .collect();
        }
        if let Some(query) = mention::active_query(draft) {
            let members = r.members.iter().map(|(id, name)| (*id, name.as_str()));
            return mention::suggestions(query.text, members)
                .into_iter()
                .map(|(id, name)| Suggestion::Member {
                    id,
                    name: name.to_owned(),
                })
                .collect();
        }
        if let Some(query) = emoji::active_query(draft) {
            return emoji::suggestions(query.text)
                .into_iter()
                .map(|(shortcode, emoji)| Suggestion::Emoji { shortcode, emoji })
                .collect();
        }
        Vec::new()
    }

    fn selected_suggestion(&self, room: RoomId) -> Option<Suggestion> {
        let suggestions = self.suggestions(room);
        let index = self
            .completion
            .selected
            .min(suggestions.len().saturating_sub(1));
        suggestions.into_iter().nth(index)
    }

    /// `/help` typed in full: Enter should run it, not complete it again.
    fn is_typed_command(&self, room: RoomId, suggestion: &Suggestion) -> bool {
        let Suggestion::Command(spec) = suggestion else {
            return false;
        };
        self.room(&room)
            .and_then(|r| command::active_query(&r.draft))
            .is_some_and(|typed| typed.eq_ignore_ascii_case(spec.name))
    }

    fn complete(&mut self, room: RoomId, suggestion: Suggestion) -> Task<Message> {
        let Some(r) = self.room_mut(&room) else {
            return Task::none();
        };
        match suggestion {
            Suggestion::Member { id, name } => {
                let Some(query) = mention::active_query(&r.draft) else {
                    return Task::none();
                };
                r.draft = mention::complete(&r.draft, query, &name);
                r.picked.push((id, name));
            }
            Suggestion::Emoji { emoji, .. } => {
                let Some(query) = emoji::active_query(&r.draft) else {
                    return Task::none();
                };
                r.draft = emoji::complete(&r.draft, query, emoji);
            }
            Suggestion::Command(spec) => {
                // Leave room for arguments; a bare "/help" can run straight away.
                r.draft = if spec.args.is_empty() {
                    format!("/{}", spec.name)
                } else {
                    format!("/{} ", spec.name)
                };
            }
        }
        let composer = r.composer.clone();
        self.completion.selected = 0;
        // Clicking a suggestion takes focus away from the composer; give it back.
        Task::batch([
            operation::focus(composer.clone()),
            operation::move_cursor_to_end(composer),
        ])
    }

    /// Put the cursor in a room's message box.
    fn focus_composer(&self, room: RoomId) -> Task<Message> {
        self.room(&room).map_or_else(Task::none, |r| {
            Task::batch([
                operation::focus(r.composer.clone()),
                operation::move_cursor_to_end(r.composer.clone()),
            ])
        })
    }

    fn on_completion_key(&mut self, action: CompletionKey) -> Task<Message> {
        let Some(room) = self.completion.room else {
            return Task::none();
        };
        let count = self.suggestions(room).len();
        if count == 0 {
            return Task::none();
        }
        let selected = self.completion.selected;
        match action {
            CompletionKey::Complete => {
                if let Some(suggestion) = self.selected_suggestion(room) {
                    return self.complete(room, suggestion);
                }
            }
            CompletionKey::Next => {
                self.completion.selected = selected
                    .saturating_add(1)
                    .checked_rem(count)
                    .unwrap_or_default();
            }
            CompletionKey::Previous => {
                self.completion.selected = selected
                    .checked_sub(1)
                    .unwrap_or_else(|| count.saturating_sub(1));
            }
            CompletionKey::Dismiss => self.completion.dismissed = true,
        }
        Task::none()
    }

    fn on_net_event(&mut self, event: net::Event) -> Task<Message> {
        use net::Event as E;
        match event {
            E::Ready { commands, nickname } => {
                self.commands = Some(commands);

                if let Some(nickname) = nickname
                    && self.status == Status::Idle
                {
                    self.nickname = nickname;
                    self.status = Status::Starting;
                    self.send(net::Command::Start {
                        nickname: self.nickname.clone(),
                    });
                }
            }
            E::Started { id } => self.status = Status::Online { id },
            E::Error(e) => {
                if self.status == Status::Starting {
                    self.status = Status::Failed(e);
                } else {
                    self.error = Some(e);
                }
            }

            E::RoomOpened {
                room,
                name,
                restored,
            } => return self.on_room_opened(room, &name, restored),
            E::History {
                room,
                messages,
                names,
            } => {
                let lines: Vec<Line> = messages.into_iter().map(|m| self.line_for(m)).collect();
                if let Some(r) = self.room_mut(&room) {
                    r.known_names.extend(names);
                    for line in lines {
                        r.push_line(line);
                    }
                }
            }
            E::RoomClosed(room) => {
                self.rooms.retain(|r| r.id != room);
                for (_, state) in self.panes.iter_mut() {
                    if state.room == Some(room) {
                        state.room = None;
                    }
                }
            }
            E::Invite { room, ticket } => {
                if let Some(r) = self.room_mut(&room) {
                    r.invite = Some(ticket.clone());
                    r.system("Invite copied to clipboard. Anyone who has it can read this room, so share it privately.");
                }
                return iced::clipboard::write(ticket);
            }

            E::Message { room, message } => self.on_message(room, message),
            E::Member { room, id, name } => {
                if let Some(r) = self.room_mut(&room) {
                    r.known_names.insert(id, name.clone());
                    match r.members.insert(id, name.clone()) {
                        None => r.event(format!("→ {name} joined")),
                        Some(old) if old != name => {
                            r.event(format!("{old} is now known as {name}"));
                        }
                        Some(_) => {}
                    }
                }
            }
            E::Name { room, id, name } => {
                if let Some(r) = self.room_mut(&room) {
                    r.known_names.insert(id, name);
                }
            }
            E::MemberLeft { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    let name = r.name_of(&id);
                    r.members.remove(&id);
                    r.event(format!("← {name} left"));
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

    fn on_room_opened(&mut self, room: RoomId, name: &str, restored: bool) -> Task<Message> {
        let mut r = Room::new(room, name.to_owned());
        if !restored {
            r.system(format!("Joined {name}. All messages are e2e encrypted and are stored locally on users' devices."));
            r.system("Use \"invite\" in the toolbar to get an invite code.");
        }

        self.rooms.push(r);

        if let Some(state) = self.panes.get_mut(self.focus)
            && (!restored || state.room.is_none())
        {
            state.room = Some(room);
        }

        self.focus_composer(room)
    }

    fn on_message(&mut self, room: RoomId, message: ChatMessage) {
        let visible = self.is_visible(room);
        let line = self.line_for(message);
        let highlight = line.highlight;
        if let Some(r) = self.room_mut(&room) {
            r.push_line(line);
            if !visible {
                r.unread = r.unread.saturating_add(1);
                if highlight {
                    r.highlights = r.highlights.saturating_add(1);
                }
            }
        }
    }

    fn line_for(&self, message: ChatMessage) -> Line {
        let me = match &self.status {
            Status::Online { id } => Some(*id),
            _ => None,
        };

        let ChatMessage {
            id,
            from,
            text,
            mentions,
            action,
            sent_at,
        } = message;

        let mine = me == Some(from);

        Line {
            id,
            author: if mine { Author::Me } else { Author::Peer(from) },
            text,
            at: DateTime::<Local>::from(sent_at),
            highlight: !mine && me.is_some_and(|me| mentions.contains(&me)),
            mentions,
            action,
        }
    }

    // ==================================================================
    // panes
    // ==================================================================

    /// Show a room: focus the pane that already has it, or put it in the
    /// focused pane.
    fn show_room(&mut self, room: RoomId) {
        let existing = self
            .panes
            .iter()
            .find(|(_, state)| state.room == Some(room))
            .map(|(pane, _)| *pane);
        match existing {
            Some(pane) => self.focus = pane,
            None => {
                if let Some(state) = self.panes.get_mut(self.focus) {
                    state.room = Some(room);
                }
            }
        }
        self.mark_read(room);
    }

    fn focus_pane(&mut self, pane: Pane) {
        self.focus = pane;
        if let Some(room) = self.panes.get(pane).and_then(|s| s.room) {
            self.mark_read(room);
        }
    }

    fn mark_read(&mut self, room: RoomId) {
        if let Some(r) = self.room_mut(&room) {
            r.unread = 0;
            r.highlights = 0;
        }
    }

    pub fn is_visible(&self, room: RoomId) -> bool {
        self.panes.iter().any(|(_, state)| state.room == Some(room))
    }

    pub fn focused_room(&self) -> Option<RoomId> {
        self.panes.get(self.focus).and_then(|s| s.room)
    }

    // ---- helpers -------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use iroh::SecretKey;
    use iroh_gossip::TopicId;

    use super::*;

    fn room_id(n: u8) -> RoomId {
        TopicId::from_bytes([n; 32])
    }

    fn open(app: &mut App, n: u8) -> RoomId {
        let room = room_id(n);
        let _ = app.update(Message::Net(net::Event::RoomOpened {
            room,
            name: format!("room {n}"),
            restored: false,
        }));
        room
    }

    fn chat(from: EndpointId, text: &str, mentions: Vec<EndpointId>) -> ChatMessage {
        ChatMessage {
            id: MessageId::random(),
            from,
            text: text.into(),
            mentions,
            action: false,
            sent_at: SystemTime::now(),
        }
    }

    fn receive(app: &mut App, room: RoomId) {
        receive_mentioning(app, room, vec![]);
    }

    fn receive_mentioning(app: &mut App, room: RoomId, mentions: Vec<EndpointId>) {
        let _ = app.update(Message::Net(net::Event::Message {
            room,
            message: chat(SecretKey::generate().public(), "hi", mentions),
        }));
    }

    fn member(app: &mut App, room: RoomId, name: &str) -> EndpointId {
        let id = SecretKey::generate().public();
        let _ = app.update(Message::Net(net::Event::Member {
            room,
            id,
            name: name.into(),
        }));
        id
    }

    /// Capture what the app sends to the network worker.
    fn wire_up(app: &mut App) -> mpsc::Receiver<net::Command> {
        let (tx, rx) = mpsc::channel(16);
        app.commands = Some(tx);
        rx
    }

    fn type_draft(app: &mut App, room: RoomId, text: &str) {
        let _ = app.update(Message::DraftChanged(room, text.into()));
    }

    fn draft(app: &App, room: RoomId) -> String {
        app.room(&room)
            .map_or_else(String::new, |r| r.draft.clone())
    }

    fn sent_mentions(rx: &mut mpsc::Receiver<net::Command>) -> Vec<EndpointId> {
        match rx.try_recv() {
            Ok(net::Command::Send { mentions, .. }) => mentions,
            other => panic!("expected a Send command, got {other:?}"),
        }
    }

    #[test]
    fn typing_at_opens_suggestions_and_tab_completes() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let maria = member(&mut app, room, "maria");
        let _mariana = member(&mut app, room, "Mariana");
        let _bob = member(&mut app, room, "bob");

        type_draft(&mut app, room, "thanks @mar");
        let names: Vec<_> = app
            .suggestions(room)
            .into_iter()
            .filter_map(|s| match s {
                Suggestion::Member { name, .. } => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["maria", "Mariana"]);

        let _ = app.update(Message::CompletionKey(CompletionKey::Complete));
        assert_eq!(draft(&app, room), "thanks @maria ");
        assert!(
            app.suggestions(room).is_empty(),
            "list closes after completing"
        );
        assert_eq!(
            app.room(&room).map(|r| r.picked.clone()),
            Some(vec![(maria, "maria".into())])
        );
    }

    #[test]
    fn arrows_wrap_and_enter_picks_while_list_is_open() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        member(&mut app, room, "ana");
        member(&mut app, room, "anabel");
        let mut rx = wire_up(&mut app);

        type_draft(&mut app, room, "@an");
        let _ = app.update(Message::CompletionKey(CompletionKey::Previous)); // wraps to the last
        assert_eq!(app.completion.selected, 1);
        let _ = app.update(Message::CompletionKey(CompletionKey::Next)); // wraps to the first
        assert_eq!(app.completion.selected, 0);
        let _ = app.update(Message::CompletionKey(CompletionKey::Next));

        // Enter completes instead of sending...
        let _ = app.update(Message::Send(room));
        assert_eq!(draft(&app, room), "@anabel ");
        assert!(rx.try_recv().is_err(), "nothing sent yet");

        // ...and sends once the list is closed
        let _ = app.update(Message::Send(room));
        assert_eq!(sent_mentions(&mut rx).len(), 1);
    }

    #[test]
    fn escape_dismisses_until_the_draft_changes() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        member(&mut app, room, "ana");
        type_draft(&mut app, room, "@a");
        let _ = app.update(Message::CompletionKey(CompletionKey::Dismiss));
        assert_eq!(app.suggestions(room), Vec::<Suggestion>::new());
        type_draft(&mut app, room, "@an");
        assert_eq!(app.suggestions(room).len(), 1);
    }

    #[test]
    fn sending_resolves_picked_and_typed_mentions() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let sam_a = member(&mut app, room, "sam");
        let sam_b = member(&mut app, room, "sam");
        let bob = member(&mut app, room, "bob");
        let mut rx = wire_up(&mut app);

        // Pick the second "sam" explicitly from the list.
        type_draft(&mut app, room, "@sa");
        let index = app
            .suggestions(room)
            .iter()
            .position(|s| matches!(s, Suggestion::Member { id, .. } if *id == sam_b))
            .expect("second sam is listed");
        let _ = app.update(Message::PickSuggestion(room, index));
        // Type bob's name by hand, no autocomplete.
        let typed = format!("{}and @Bob, thanks", draft(&app, room));
        type_draft(&mut app, room, &typed);
        let _ = app.update(Message::Send(room));

        let mentions = sent_mentions(&mut rx);
        assert_eq!(
            mentions,
            vec![sam_b, bob],
            "the picked sam, not the other one"
        );
        assert!(!mentions.contains(&sam_a));
        let line = app.room(&room).and_then(|r| r.lines.last()).cloned();
        assert_eq!(line.map(|l| l.mentions), Some(vec![sam_b, bob]));
        assert!(app.room(&room).is_some_and(|r| r.picked.is_empty()));
    }

    #[test]
    fn being_mentioned_highlights_and_counts() {
        let (mut app, _) = App::new();
        let me = SecretKey::generate().public();
        app.status = Status::Online { id: me };
        let a = open(&mut app, 1);
        let _b = open(&mut app, 2); // a is hidden now
        receive_mentioning(&mut app, a, vec![me]);
        receive_mentioning(&mut app, a, vec![SecretKey::generate().public()]);
        receive(&mut app, a);

        let r = app.room(&a).expect("room a");
        assert_eq!((r.unread, r.highlights), (3, 1));
        let flags: Vec<_> = r
            .lines
            .iter()
            .filter(|l| l.author != Author::System)
            .map(|l| l.highlight)
            .collect();
        assert_eq!(flags, [true, false, false]);

        let _ = app.update(Message::Select(a));
        assert_eq!(app.room(&a).map(|r| r.highlights), Some(0));
    }

    fn pane_rooms(app: &App) -> Vec<Option<RoomId>> {
        app.panes.iter().map(|(_, s)| s.room).collect()
    }

    #[test]
    fn opened_room_replaces_focused_pane() {
        let (mut app, _) = App::new();
        let a = open(&mut app, 1);
        assert_eq!(app.focused_room(), Some(a));
        let b = open(&mut app, 2);
        assert_eq!(app.focused_room(), Some(b));
        assert_eq!(app.rooms.len(), 2);
    }

    #[test]
    fn unread_counts_only_hidden_rooms() {
        let (mut app, _) = App::new();
        let a = open(&mut app, 1);
        let b = open(&mut app, 2); // a is now hidden
        receive(&mut app, a);
        receive(&mut app, a);
        receive(&mut app, b);
        assert_eq!(app.room(&a).map(|r| r.unread), Some(2));
        assert_eq!(app.room(&b).map(|r| r.unread), Some(0));

        let _ = app.update(Message::Select(a));
        assert_eq!(app.room(&a).map(|r| r.unread), Some(0));
    }

    #[test]
    fn split_then_select_focuses_existing_pane() {
        let (mut app, _) = App::new();
        let a = open(&mut app, 1);
        let first = app.focus;
        let _ = app.update(Message::Split(first, pane_grid::Axis::Vertical));
        assert_ne!(app.focus, first);
        let b = open(&mut app, 2); // lands in the new pane
        assert_eq!(app.panes.len(), 2);
        assert!(app.is_visible(a) && app.is_visible(b));

        // Selecting a room already on screen focuses its pane instead of duplicating it.
        let _ = app.update(Message::Select(a));
        assert_eq!(app.focus, first);
        assert_eq!(
            pane_rooms(&app).iter().filter(|r| **r == Some(a)).count(),
            1
        );
    }

    #[test]
    fn closing_panes() {
        let (mut app, _) = App::new();
        let a = open(&mut app, 1);
        let first = app.focus;
        let _ = app.update(Message::Split(first, pane_grid::Axis::Horizontal));
        let second = app.focus;
        let _ = app.update(Message::ClosePane(second));
        assert_eq!(app.panes.len(), 1);
        assert_eq!(app.focus, first);

        // The last pane is cleared rather than removed.
        let _ = app.update(Message::ClosePane(first));
        assert_eq!(app.panes.len(), 1);
        assert_eq!(app.focused_room(), None);
        assert!(
            app.room(&a).is_some(),
            "closing a pane doesn't leave the room"
        );
    }

    #[test]
    fn leaving_clears_panes_showing_the_room() {
        let (mut app, _) = App::new();
        let a = open(&mut app, 1);
        let _ = app.update(Message::Net(net::Event::RoomClosed(a)));
        assert!(app.rooms.is_empty());
        assert_eq!(pane_rooms(&app), vec![None]);
    }

    #[test]
    fn nick_colors_are_stable_and_from_the_palette() {
        let id = SecretKey::generate().public();
        let c = theme::nick_color(id.as_bytes());
        assert_eq!(c, theme::nick_color(id.as_bytes()));
        assert_ne!(c, theme::TEXT);
    }

    fn sent(rx: &mut mpsc::Receiver<net::Command>) -> net::Command {
        rx.try_recv().expect("a command was sent")
    }

    fn last_line(app: &App, room: RoomId) -> Line {
        app.room(&room)
            .and_then(|r| r.lines.last().cloned())
            .expect("a line")
    }

    #[test]
    fn slash_command_autocomplete_then_run() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let mut rx = wire_up(&mut app);

        type_draft(&mut app, room, "/he");
        assert_eq!(app.suggestions(room).len(), 1);
        let _ = app.update(Message::CompletionKey(CompletionKey::Complete));
        assert_eq!(draft(&app, room), "/help");

        // Fully typed: Enter runs it instead of completing again.
        let _ = app.update(Message::Send(room));
        assert_eq!(draft(&app, room), "");
        assert!(rx.try_recv().is_err(), "/help is local");
        assert!(last_line(&app, room).text.contains("Emoji"));
    }

    #[test]
    fn me_sends_an_action_with_emoji_and_mentions() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let ana = member(&mut app, room, "ana");
        let mut rx = wire_up(&mut app);

        type_draft(&mut app, room, "/me waves at @ana :wave:");
        let _ = app.update(Message::Send(room));
        match sent(&mut rx) {
            net::Command::Send {
                text,
                mentions,
                action,
                ..
            } => {
                assert_eq!(text, "waves at @ana 👋");
                assert_eq!(mentions, vec![ana]);
                assert!(action);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(last_line(&app, room).action);
    }

    #[test]
    fn nick_renames_everywhere() {
        let (mut app, _) = App::new();
        app.nickname = "sam".into();
        let a = open(&mut app, 1);
        let b = open(&mut app, 2);
        let mut rx = wire_up(&mut app);

        type_draft(&mut app, a, "/nick Samantha");
        let _ = app.update(Message::Send(a));
        assert_eq!(app.nickname, "Samantha");
        assert!(matches!(sent(&mut rx), net::Command::SetNickname(n) if n == "Samantha"));
        assert!(
            last_line(&app, b).text.contains("Samantha"),
            "every room is told"
        );
    }

    #[test]
    fn bad_commands_keep_the_draft() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let mut rx = wire_up(&mut app);
        type_draft(&mut app, room, "/nick");
        let _ = app.update(Message::Send(room));
        assert_eq!(draft(&app, room), "/nick");
        assert!(last_line(&app, room).text.starts_with("Usage"));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn shrug_and_double_slash_send_text() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let mut rx = wire_up(&mut app);
        type_draft(&mut app, room, "/shrug ok");
        let _ = app.update(Message::Send(room));
        assert!(
            matches!(sent(&mut rx), net::Command::Send { text, .. } if text.starts_with("ok ¯"))
        );
        type_draft(&mut app, room, "//shrug is a command");
        let _ = app.update(Message::Send(room));
        assert!(
            matches!(sent(&mut rx), net::Command::Send { text, .. } if text == "/shrug is a command")
        );
    }

    #[test]
    fn emoji_autocomplete() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        type_draft(&mut app, room, "we shipped :tad");
        assert!(matches!(
            app.suggestions(room).first(),
            Some(Suggestion::Emoji {
                shortcode: "tada",
                ..
            })
        ));
        let _ = app.update(Message::CompletionKey(CompletionKey::Complete));
        assert_eq!(draft(&app, room), "we shipped 🎉 ");
    }

    #[test]
    fn clear_and_spoiler_reveal() {
        let (mut app, _) = App::new();
        let room = open(&mut app, 1);
        let _ = app.update(Message::RevealSpoiler(room, 0, 0));
        assert!(
            app.room(&room)
                .is_some_and(|r| r.revealed.contains(&(0, 0)))
        );
        type_draft(&mut app, room, "/clear");
        let _ = app.update(Message::Send(room));
        let r = app.room(&room).expect("room");
        assert_eq!(r.lines.len(), 1, "only the 'cleared' notice remains");
        assert!(r.revealed.is_empty());
    }
}
