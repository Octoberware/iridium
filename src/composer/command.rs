//! `/commands` typed into the composer.

/// One entry in the command list (and the autocomplete popup).
#[derive(Debug, PartialEq, Eq)]
pub struct Spec {
    pub name: &'static str,
    /// Argument hint, e.g. `<name>`; empty when the command takes none.
    pub args: &'static str,
    pub help: &'static str,
}

impl Spec {
    pub fn usage(&self) -> String {
        if self.args.is_empty() {
            format!("/{}", self.name)
        } else {
            format!("/{} {}", self.name, self.args)
        }
    }
}

pub const COMMANDS: &[Spec] = &[
    Spec {
        name: "help",
        args: "",
        help: "List commands and formatting",
    },
    Spec {
        name: "me",
        args: "<action>",
        help: "Say something in the third person",
    },
    Spec {
        name: "nick",
        args: "<name>",
        help: "Change your display name",
    },
    Spec {
        name: "shrug",
        args: "[message]",
        help: "Append a shrug",
    },
    Spec {
        name: "tableflip",
        args: "[message]",
        help: "Flip a table",
    },
    Spec {
        name: "unflip",
        args: "[message]",
        help: "Put the table back",
    },
    Spec {
        name: "spoiler",
        args: "<text>",
        help: "Send text hidden until clicked",
    },
    Spec {
        name: "msg",
        args: "<name> [message]",
        help: "Talk to a member privately",
    },
    Spec {
        name: "topic",
        args: "[text]",
        help: "Show or set the topic; -delete clears it",
    },
    Spec {
        name: "kick",
        args: "<name> [reason]",
        help: "Remove a member (room founder only)",
    },
    Spec {
        name: "ban",
        args: "[name] [reason]",
        help: "Keep a member out, or list bans",
    },
    Spec {
        name: "unban",
        args: "<name>",
        help: "Let a banned member back in",
    },
    Spec {
        name: "invite",
        args: "",
        help: "Copy an invite to this room",
    },
    Spec {
        name: "clear",
        args: "",
        help: "Clear this room's messages on this device",
    },
    Spec {
        name: "create",
        args: "<room name>",
        help: "Create a new room",
    },
    Spec {
        name: "join",
        args: "<invite>",
        help: "Join a room with an invite",
    },
    Spec {
        name: "leave",
        args: "",
        help: "Leave this room",
    },
];

// Markdown-escaped so the underscores aren't read as underline.
const SHRUG: &str = r"¯\\\_(ツ)\_/¯";
const TABLEFLIP: &str = "(╯°□°)╯︵ ┻━┻";
const UNFLIP: &str = "┬─┬ノ( º _ ºノ)";

/// A parsed command, ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    /// Send this text as an ordinary message (/shrug, /spoiler, `//text`…).
    Say(String),
    Me(String),
    Nick(String),
    /// The name and the message, still in one piece. Only the app knows the
    /// members, and names may contain spaces. The same goes for those below.
    Msg(String),
    /// Show the topic
    Topic,
    /// Empty clears it
    SetTopic(String),
    Kick(String),
    /// List who is banned
    Bans,
    Ban(String),
    Unban(String),
    Invite,
    Clear,
    Create(String),
    Join(String),
    Leave,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// Plain text: send as a message.
    NotACommand,
    Command(Command),
    /// Unknown command or missing argument; the text says what's wrong.
    Error(String),
}

pub fn parse(input: &str) -> Parsed {
    let input = input.trim();
    let Some(rest) = input.strip_prefix('/') else {
        return Parsed::NotACommand;
    };
    // "//text" sends "/text" literally.
    if rest.starts_with('/') {
        return Parsed::Command(Command::Say(rest.to_owned()));
    }
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let args = args.trim();
    let name = name.to_lowercase();

    let Some(spec) = COMMANDS.iter().find(|c| c.name == name) else {
        return Parsed::Error(format!("Unknown command /{name}. Type /help for a list."));
    };
    let needs_args = spec.args.starts_with('<');
    if needs_args && args.is_empty() {
        return Parsed::Error(format!("Usage: {}", spec.usage()));
    }

    let with = |suffix: &str| {
        if args.is_empty() {
            suffix.to_owned()
        } else {
            format!("{args} {suffix}")
        }
    };
    let command = match spec.name {
        "help" => Command::Help,
        "me" => Command::Me(args.to_owned()),
        "nick" => Command::Nick(args.to_owned()),
        "shrug" => Command::Say(with(SHRUG)),
        "tableflip" => Command::Say(with(TABLEFLIP)),
        "unflip" => Command::Say(with(UNFLIP)),
        "spoiler" => Command::Say(format!("||{args}||")),
        "msg" => Command::Msg(args.to_owned()),
        "topic" if args.is_empty() => Command::Topic,
        "topic" if args == "-delete" => Command::SetTopic(String::new()),
        "topic" => Command::SetTopic(args.to_owned()),
        "kick" => Command::Kick(args.to_owned()),
        "ban" if args.is_empty() => Command::Bans,
        "ban" => Command::Ban(args.to_owned()),
        "unban" => Command::Unban(args.to_owned()),
        "invite" => Command::Invite,
        "clear" => Command::Clear,
        "create" => Command::Create(args.to_owned()),
        "join" => Command::Join(args.to_owned()),
        "leave" => Command::Leave,
        _ => return Parsed::Error(format!("/{name} isn't implemented")),
    };
    Parsed::Command(command)
}

/// The command name being typed: `/na` → `na`, until the first space.
pub fn active_query(draft: &str) -> Option<&str> {
    let rest = draft.strip_prefix('/')?;
    (!rest.starts_with('/') && !rest.contains(char::is_whitespace)).then_some(rest)
}

/// Commands whose names start with `query`.
pub fn suggestions(query: &str) -> Vec<&'static Spec> {
    let query = query.to_lowercase();
    COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(&query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_and_arguments() {
        assert_eq!(parse("hello"), Parsed::NotACommand);
        assert_eq!(parse("/help"), Parsed::Command(Command::Help));
        assert_eq!(
            parse("  /ME  waves hello "),
            Parsed::Command(Command::Me("waves hello".into()))
        );
        assert_eq!(
            parse("/nick sam"),
            Parsed::Command(Command::Nick("sam".into()))
        );
        assert_eq!(
            parse("/spoiler it was him"),
            Parsed::Command(Command::Say("||it was him||".into()))
        );
        assert_eq!(
            parse("//not a command"),
            Parsed::Command(Command::Say("/not a command".into()))
        );
    }

    #[test]
    fn topic_and_ban_do_something_else_without_arguments() {
        let command = |input| match parse(input) {
            Parsed::Command(command) => command,
            other => panic!("{other:?}"),
        };
        assert_eq!(command("/topic"), Command::Topic);
        assert_eq!(command("/topic -delete"), Command::SetTopic(String::new()));
        assert_eq!(command("/topic hi all"), Command::SetTopic("hi all".into()));
        assert_eq!(command("/ban"), Command::Bans);
        assert_eq!(command("/ban sam rude"), Command::Ban("sam rude".into()));
        assert!(matches!(parse("/kick"), Parsed::Error(_)));
        assert!(matches!(parse("/msg"), Parsed::Error(_)));
    }

    #[test]
    fn optional_message_before_kaomoji() {
        assert_eq!(parse("/shrug"), Parsed::Command(Command::Say(SHRUG.into())));
        assert_eq!(
            parse("/tableflip mondays"),
            Parsed::Command(Command::Say(format!("mondays {TABLEFLIP}")))
        );
    }

    #[test]
    fn reports_errors() {
        assert_eq!(parse("/nick"), Parsed::Error("Usage: /nick <name>".into()));
        assert!(
            matches!(parse("/frobnicate"), Parsed::Error(e) if e.contains("Unknown command /frobnicate"))
        );
    }

    #[test]
    fn shrug_renders_with_its_arm() {
        let text: String = crate::composer::markdown::parse(SHRUG)
            .iter()
            .filter_map(|s| SHRUG.get(s.range.clone()))
            .collect();
        assert_eq!(text, "¯\\_(ツ)_/¯");
    }

    #[test]
    fn suggests_by_prefix() {
        assert_eq!(active_query("/ni"), Some("ni"));
        assert_eq!(active_query("/nick sam"), None);
        assert_eq!(active_query("//x"), None);
        assert_eq!(active_query("hi"), None);
        let names: Vec<_> = suggestions("s").iter().map(|c| c.name).collect();
        assert_eq!(names, ["shrug", "spoiler"]);
        assert_eq!(suggestions("").len(), COMMANDS.len());
    }
}
