//! Application state and the Elm-style update and view loop

use chrono::{DateTime, Local};
use futures::channel::mpsc;
use iced::keyboard::{self, key};
use iced::widget::pane_grid::{self, Pane};
use iced::widget::{self, operation, stack};
use iced::{Element, Subscription, Task, Theme, event, window};
use iridium_net::{self as net, ChatMessage};
use iridium_protocol::{EndpointId, MessageId, RoomId};

use crate::composer::command::{self, Command, Parsed};
use crate::model::{Author, Line, Room, Status, short_id};
use crate::{
    appearance::theme,
    composer::{emoji, mention, target},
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

    // About window
    OpenAbout,
    CloseAbout,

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
    pub about_open: bool,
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
            about_open: false,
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

            Message::OpenAbout => self.about_open = true,
            Message::CloseAbout => return self.close_about(),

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

    /// Hide the About window and go back to typing in the focused room
    fn close_about(&mut self) -> Task<Message> {
        self.about_open = false;
        self.focused_room()
            .map_or_else(Task::none, |room| self.focus_composer(room))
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
                self.run_command(room, cmd).unwrap_or_else(|e| {
                    if let Some(r) = self.room_mut(&room) {
                        r.draft = input;
                        r.system(e);
                    }
                    Task::none()
                })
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

    /// An error means nothing was done, so the draft is kept for fixing
    fn run_command(&mut self, room: RoomId, cmd: Command) -> Result<Task<Message>, String> {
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
                    return Ok(Task::none());
                }
                self.nickname.clone_from(&name);
                for r in &mut self.rooms {
                    r.system(format!("You are now known as {name}"));
                }
                self.send(net::Command::SetNickname(name));
            }
            Command::Msg(args) => return self.message_privately(room, &args),
            Command::Topic => {
                if let Some(r) = self.room_mut(&room) {
                    let topic = if r.topic.is_empty() {
                        "No topic is set. Use /topic <text> to set one.".to_owned()
                    } else {
                        format!("Topic: {}", r.topic)
                    };
                    r.system(topic);
                }
            }
            Command::SetTopic(text) => {
                self.require_group(room)?;
                let text = emoji::replace_shortcodes(&text);
                let length = text.chars().count();
                if length > net::MAX_SUBJECT_CHARS {
                    return Err(format!(
                        "That topic is too long ({length} characters, max {})",
                        net::MAX_SUBJECT_CHARS
                    ));
                }
                self.send(net::Command::SetSubject { room, text });
            }
            Command::Bans => self.list_bans(room),
            Command::Kick(args) => {
                let (id, reason) = self.moderation_target(room, &args)?;
                self.send(net::Command::Kick { room, id, reason });
            }
            Command::Ban(args) => {
                let (id, reason) = self.moderation_target(room, &args)?;
                self.send(net::Command::Ban { room, id, reason });
            }
            Command::Unban(args) => {
                let (id, _) = self.moderation_target(room, &args)?;
                if !self.room(&room).is_some_and(|r| r.banned.contains(&id)) {
                    return Err("They aren't banned".into());
                }
                self.send(net::Command::Unban { room, id });
            }
            Command::Invite => {
                self.require_group(room)?;
                self.send(net::Command::Invite { room });
            }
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
        Ok(Task::none())
    }

    fn require_group(&self, room: RoomId) -> Result<(), String> {
        if self.room(&room).is_some_and(|r| r.direct.is_some()) {
            return Err("That doesn't work in a private conversation".into());
        }
        Ok(())
    }

    /// `/msg`: open the conversation with someone from any of our rooms
    fn message_privately(&mut self, room: RoomId, args: &str) -> Result<Task<Message>, String> {
        let everyone: Vec<_> = self.rooms.iter().flat_map(Room::everyone).collect();
        let picked = self.room_mut(&room).map(|r| std::mem::take(&mut r.picked));
        let (peer, text) = target::split(args, &picked.unwrap_or_default(), &everyone)?;
        if self.is_me(&peer) {
            return Err("You can't message yourself".into());
        }

        if let Some(open) = self.rooms.iter().find(|r| r.direct == Some(peer)) {
            let open = open.id;
            self.show_room(open);
            self.send_text(open, text, false);
            return Ok(self.focus_composer(open));
        }
        let text = emoji::replace_shortcodes(text);
        if text.len() > net::MAX_TEXT_BYTES {
            return Err("That message is too long".into());
        }
        let name = everyone
            .into_iter()
            .find(|(id, _)| *id == peer)
            .map_or_else(|| short_id(&peer), |(_, name)| name);
        // The worker opens it and sends back `RoomOpened`, which shows it.
        self.send(net::Command::Direct {
            peer,
            name,
            text: (!text.is_empty()).then_some(text),
        });
        Ok(Task::none())
    }

    /// The member and reason in `/kick`, `/ban` and `/unban`. The worker
    /// checks if we may, but this can say so without losing the draft.
    fn moderation_target(
        &mut self,
        room: RoomId,
        args: &str,
    ) -> Result<(EndpointId, String), String> {
        self.require_group(room)?;
        let me = self.me();
        let r = self.room_mut(&room).ok_or("You aren't in that room")?;
        match r.founder {
            Some(founder) if Some(founder) != me => {
                return Err(format!(
                    "Only {}, who founded this room, can do that",
                    r.name_of(&founder)
                ));
            }
            Some(_) => {}
            None => {
                return Err(
                    "Nobody can do that here: this room has no known founder. Rooms made by older versions never do.".into(),
                );
            }
        }
        // Someone banned before we learned their name is only known by id.
        let banned = r.banned.iter().map(|id| (*id, r.name_of(id)));
        let everyone: Vec<_> = r.everyone().chain(banned).collect();
        let picked = std::mem::take(&mut r.picked);
        let (id, reason) = target::split(args, &picked, &everyone)?;
        if Some(id) == me {
            return Err("You can't do that to yourself".into());
        }
        Ok((id, reason.to_owned()))
    }

    fn list_bans(&mut self, room: RoomId) {
        if let Some(r) = self.room_mut(&room) {
            let mut names: Vec<String> = r
                .banned
                .iter()
                .map(|id| format!("{} ({})", r.name_of(id), short_id(id)))
                .collect();
            names.sort_unstable();
            r.system(if names.is_empty() {
                "Nobody is banned from this room.".to_owned()
            } else {
                format!("Banned: {}", names.join(", "))
            });
        }
    }

    const fn me(&self) -> Option<EndpointId> {
        match &self.status {
            Status::Online { id } => Some(*id),
            _ => None,
        }
    }

    fn is_me(&self, id: &EndpointId) -> bool {
        self.me() == Some(*id)
    }

    /// Someone's name in a room, including our own
    fn name_in(&self, room: RoomId, id: &EndpointId) -> String {
        if self.is_me(id) {
            return self.nickname.clone();
        }
        self.room(&room)
            .map_or_else(|| short_id(id), |r| r.name_of(id))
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

    /// Put the cursor in a room's message box. Does nothing while the About
    /// window covers it; closing that window calls this again.
    fn focus_composer(&self, room: RoomId) -> Task<Message> {
        if self.about_open {
            return Task::none();
        }
        self.room(&room).map_or_else(Task::none, |r| {
            Task::batch([
                operation::focus(r.composer.clone()),
                operation::move_cursor_to_end(r.composer.clone()),
            ])
        })
    }

    fn on_completion_key(&mut self, action: CompletionKey) -> Task<Message> {
        // The About window covers the composer, so it takes Escape and keeps the
        // other keys away from the autocomplete list.
        if self.about_open {
            return if action == CompletionKey::Dismiss {
                self.close_about()
            } else {
                Task::none()
            };
        }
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
                direct,
                requested,
            } => return self.on_room_opened(room, name, direct, requested),
            E::History {
                room,
                messages,
                names,
            } => self.on_history(room, messages, names),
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
            E::Member { room, id, name } => self.on_member(room, id, &name),
            E::Name { room, id, name } => {
                if let Some(r) = self.room_mut(&room) {
                    r.known_names.insert(id, name);
                }
            }
            E::Subject {
                room,
                subject,
                recent,
            } => self.on_subject(room, subject, recent),
            E::Founder { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    r.founder = Some(id);
                }
            }
            E::Kicked { .. } | E::Banned { .. } | E::Unbanned { .. } | E::Removed { .. } => {
                self.on_moderation(event);
            }
            E::MemberLeft { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    let name = r.name_of(&id);
                    r.members.remove(&id);
                    r.event(format!("← {name} left"));
                }
            }
            E::MemberTimedOut { room, id } => {
                if let Some(r) = self.room_mut(&room) {
                    let name = r.name_of(&id);
                    r.members.remove(&id);
                    r.event(format!("← {name} timed out"));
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

    fn on_history(
        &mut self,
        room: RoomId,
        messages: Vec<ChatMessage>,
        names: Vec<(EndpointId, String)>,
    ) {
        let lines: Vec<Line> = messages.into_iter().map(|m| self.line_for(m)).collect();
        if let Some(r) = self.room_mut(&room) {
            r.known_names.extend(names);
            for line in lines {
                r.push_line(line);
            }
        }
    }

    fn on_member(&mut self, room: RoomId, id: EndpointId, name: &str) {
        if let Some(r) = self.room_mut(&room) {
            r.known_names.insert(id, name.to_owned());
            match r.members.insert(id, name.to_owned()) {
                None => r.event(format!("→ {name} joined")),
                Some(old) if old != name => {
                    r.event(format!("{old} is now known as {name}"));
                }
                Some(_) => {}
            }
        }
    }

    fn on_subject(&mut self, room: RoomId, subject: net::Subject, recent: bool) {
        let by = self.name_in(room, &subject.by);
        if let Some(r) = self.room_mut(&room) {
            if recent {
                r.event(if subject.text.is_empty() {
                    format!("{by} cleared the topic")
                } else {
                    format!("{by} changed the topic to: {}", subject.text)
                });
            }
            r.topic = subject.text;
        }
    }

    /// Someone was kicked, banned or unbanned, possibly us
    fn on_moderation(&mut self, event: net::Event) {
        use net::Event as E;
        let because = |reason: &str| {
            if reason.is_empty() {
                String::new()
            } else {
                format!(": {reason}")
            }
        };
        match event {
            E::Kicked {
                room,
                id,
                by,
                reason,
            } => {
                let by = self.name_in(room, &by);
                if let Some(r) = self.room_mut(&room) {
                    let name = r.name_of(&id);
                    r.members.remove(&id);
                    r.event(format!("← {by} kicked {name}{}", because(&reason)));
                }
            }
            E::Banned {
                room,
                id,
                by,
                reason,
                recent,
            } => {
                let by = self.name_in(room, &by);
                if let Some(r) = self.room_mut(&room) {
                    let name = r.name_of(&id);
                    r.members.remove(&id);
                    r.banned.insert(id);
                    if recent {
                        r.event(format!("← {by} banned {name}{}", because(&reason)));
                    }
                }
            }
            E::Unbanned {
                room,
                id,
                by,
                recent,
            } => {
                let by = self.name_in(room, &by);
                if let Some(r) = self.room_mut(&room) {
                    r.banned.remove(&id);
                    if recent {
                        let name = r.name_of(&id);
                        r.event(format!("{by} unbanned {name}"));
                    }
                }
            }
            // The room closes next, so this can't go in its message list.
            E::Removed {
                room,
                by,
                reason,
                banned,
            } => {
                let by = self.name_in(room, &by);
                let what = if banned { "banned" } else { "kicked" };
                let name = self.room(&room).map(Room::title).unwrap_or_default();
                self.error = Some(format!(
                    "{by} {what} you from \"{name}\"{}",
                    because(&reason)
                ));
            }
            _ => {}
        }
    }

    fn on_room_opened(
        &mut self,
        room: RoomId,
        name: String,
        direct: Option<EndpointId>,
        requested: bool,
    ) -> Task<Message> {
        let mut r = Room::new(room, name, direct);
        if requested && direct.is_some() {
            r.system(format!(
                "Only you and {} can read this conversation.",
                r.title()
            ));
            r.system("They get your messages when you are both online.");
        } else if requested {
            let name = &r.name;
            r.system(format!("Joined {name}. All messages are e2e encrypted and are stored locally on users' devices."));
            r.system("Use \"invite\" in the toolbar to get an invite code.");
        }

        self.rooms.push(r);

        if let Some(state) = self.panes.get_mut(self.focus)
            && (requested || state.room.is_none())
        {
            state.room = Some(room);
        }

        if requested || self.focused_room() == Some(room) {
            return self.focus_composer(room);
        }
        Task::none()
    }

    fn on_message(&mut self, room: RoomId, message: ChatMessage) {
        let visible = self.is_visible(room);
        let line = self.line_for(message);
        let highlight = line.highlight;
        if let Some(r) = self.room_mut(&room) {
            r.push_line(line);
            if !visible {
                r.unread = r.unread.saturating_add(1);
                // Every private message is meant for us
                if highlight || r.direct.is_some() {
                    r.highlights = r.highlights.saturating_add(1);
                }
            }
        }
    }

    fn line_for(&self, message: ChatMessage) -> Line {
        let me = self.me();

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
        let screen = match &self.status {
            Status::Online { id } => ui::main::view(self, id),
            _ => ui::welcome::view(self),
        };

        // Always a stack, so opening the About window doesn't change the shape
        // of the widget tree and reset the scroll positions below it.
        stack![screen]
            .push(self.about_open.then(ui::about::view))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    struct Fixture {
        app: App,
        sent: mpsc::Receiver<net::Command>,
        me: EndpointId,
        bob: EndpointId,
        room: RoomId,
    }

    fn id() -> EndpointId {
        SecretKey::generate().public()
    }

    fn room_id(byte: u8) -> RoomId {
        RoomId::from_bytes([byte; 32])
    }

    impl Fixture {
        /// Online in a room with bob
        fn new() -> Self {
            let (commands, sent) = mpsc::channel(16);
            let (app, _) = App::new();
            let (me, bob, room) = (id(), id(), room_id(1));
            let mut fixture = Self {
                app,
                sent,
                me,
                bob,
                room,
            };
            fixture.event(net::Event::Ready {
                commands,
                nickname: None,
            });
            fixture.app.nickname = "ada".into();
            fixture.event(net::Event::Started { id: me });
            fixture.event(net::Event::RoomOpened {
                room,
                name: "club".into(),
                direct: None,
                requested: true,
            });
            fixture.event(net::Event::Member {
                room,
                id: bob,
                name: "bob".into(),
            });
            fixture
        }

        fn event(&mut self, event: net::Event) {
            let _ = self.app.update(Message::Net(event));
        }

        fn enter(&mut self, room: RoomId, text: &str) -> Option<net::Command> {
            let _ = self.app.update(Message::DraftChanged(room, text.into()));
            let _ = self.app.update(Message::Send(room));
            self.sent.try_recv().ok()
        }

        fn room(&self) -> &Room {
            self.app.room(&self.room).unwrap()
        }

        fn last_line(&self) -> &str {
            &self.room().lines.last().unwrap().text
        }
    }

    #[test]
    fn msg_opens_a_conversation_then_reuses_it() {
        let mut f = Fixture::new();
        let sent = f.enter(f.room, "/msg bob psst");
        assert!(matches!(
            sent,
            Some(net::Command::Direct { peer, text: Some(text), .. })
                if peer == f.bob && text == "psst"
        ));

        let private = room_id(2);
        f.event(net::Event::RoomOpened {
            room: private,
            name: "bob".into(),
            direct: Some(f.bob),
            requested: true,
        });
        assert_eq!(f.app.focused_room(), Some(private));
        assert_eq!(f.app.room(&private).unwrap().title(), "bob");

        let _ = f.app.update(Message::Select(f.room));
        let sent = f.enter(f.room, "/msg bob again");
        assert!(matches!(
            sent,
            Some(net::Command::Send { room, text, .. }) if room == private && text == "again"
        ));
        assert_eq!(f.app.focused_room(), Some(private));
    }

    #[test]
    fn incoming_conversation_is_flagged_but_does_not_take_over() {
        let mut f = Fixture::new();
        let private = room_id(2);
        f.event(net::Event::RoomOpened {
            room: private,
            name: "bob".into(),
            direct: Some(f.bob),
            requested: false,
        });
        f.event(net::Event::Message {
            room: private,
            message: ChatMessage {
                id: MessageId::random(),
                from: f.bob,
                text: "psst".into(),
                mentions: vec![],
                action: false,
                sent_at: std::time::SystemTime::now(),
            },
        });
        assert_eq!(f.app.focused_room(), Some(f.room));
        assert_eq!(f.app.room(&private).unwrap().highlights, 1);
    }

    #[test]
    fn a_command_that_fails_keeps_the_draft() {
        let mut f = Fixture::new();
        assert!(f.enter(f.room, "/msg bbo a long message").is_none());
        assert_eq!(f.room().draft, "/msg bbo a long message");
        assert!(f.last_line().contains("Nobody here is called bbo"));
    }

    #[test]
    fn only_the_founder_gets_to_kick() {
        let mut f = Fixture::new();
        let room = f.room;
        assert!(f.enter(room, "/kick bob").is_none());
        assert!(f.last_line().contains("no known founder"));

        f.event(net::Event::Founder { room, id: f.bob });
        assert!(f.enter(room, "/kick bob").is_none());
        assert!(f.last_line().contains("Only bob"));

        let mut f = Fixture::new();
        f.event(net::Event::Founder { room, id: f.me });
        let sent = f.enter(room, "/kick bob too loud");
        assert!(matches!(
            sent,
            Some(net::Command::Kick { id, reason, .. }) if id == f.bob && reason == "too loud"
        ));
        assert!(f.enter(room, "/unban bob").is_none(), "not banned");
    }

    #[test]
    fn shows_topic_and_ban_changes() {
        let mut f = Fixture::new();
        let (room, me, bob) = (f.room, f.me, f.bob);
        let subject = |text: &str| net::Subject {
            text: text.into(),
            by: bob,
            set_at_ms: 1,
        };
        f.event(net::Event::Subject {
            room,
            subject: subject("welcome"),
            recent: false,
        });
        assert_eq!(f.room().topic, "welcome");
        assert_ne!(f.last_line(), "bob changed the topic to: welcome");
        f.event(net::Event::Subject {
            room,
            subject: subject("hi"),
            recent: true,
        });
        assert_eq!(f.last_line(), "bob changed the topic to: hi");

        f.event(net::Event::Banned {
            room,
            id: bob,
            by: me,
            reason: "spam".into(),
            recent: true,
        });
        assert_eq!(f.last_line(), "← ada banned bob: spam");
        assert!(f.room().members.is_empty());
    }
}
