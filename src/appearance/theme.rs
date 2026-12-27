//! Gruvbox (dark) colors and  widget styles.
//!
//! Colors come straight from morhetz's `gruvbox.vim`

use std::sync::LazyLock;

use iced::{Color, Font, Theme, font};

/// The raw palette from <https://github.com/morhetz/gruvbox>
#[allow(dead_code)]
pub mod gruvbox {
    use iced::Color;

    pub const DARK0_HARD: Color = Color::from_rgb8(0x1d, 0x20, 0x21);
    pub const DARK0: Color = Color::from_rgb8(0x28, 0x28, 0x28);
    pub const DARK0_SOFT: Color = Color::from_rgb8(0x32, 0x30, 0x2f);
    pub const DARK1: Color = Color::from_rgb8(0x3c, 0x38, 0x36);
    pub const DARK2: Color = Color::from_rgb8(0x50, 0x49, 0x45);
    pub const DARK3: Color = Color::from_rgb8(0x66, 0x5c, 0x54);
    pub const DARK4: Color = Color::from_rgb8(0x7c, 0x6f, 0x64);
    pub const GRAY: Color = Color::from_rgb8(0x92, 0x83, 0x74);

    pub const LIGHT0_HARD: Color = Color::from_rgb8(0xf9, 0xf5, 0xd7);
    pub const LIGHT0: Color = Color::from_rgb8(0xfb, 0xf1, 0xc7);
    pub const LIGHT0_SOFT: Color = Color::from_rgb8(0xf2, 0xe5, 0xbc);
    pub const LIGHT1: Color = Color::from_rgb8(0xeb, 0xdb, 0xb2);
    pub const LIGHT2: Color = Color::from_rgb8(0xd5, 0xc4, 0xa1);
    pub const LIGHT3: Color = Color::from_rgb8(0xbd, 0xae, 0x93);
    pub const LIGHT4: Color = Color::from_rgb8(0xa8, 0x99, 0x84);

    pub const BRIGHT_RED: Color = Color::from_rgb8(0xfb, 0x49, 0x34);
    pub const BRIGHT_GREEN: Color = Color::from_rgb8(0xb8, 0xbb, 0x26);
    pub const BRIGHT_YELLOW: Color = Color::from_rgb8(0xfa, 0xbd, 0x2f);
    pub const BRIGHT_BLUE: Color = Color::from_rgb8(0x83, 0xa5, 0x98);
    pub const BRIGHT_PURPLE: Color = Color::from_rgb8(0xd3, 0x86, 0x9b);
    pub const BRIGHT_AQUA: Color = Color::from_rgb8(0x8e, 0xc0, 0x7c);
    pub const BRIGHT_ORANGE: Color = Color::from_rgb8(0xfe, 0x80, 0x19);

    pub const NEUTRAL_RED: Color = Color::from_rgb8(0xcc, 0x24, 0x1d);
    pub const NEUTRAL_GREEN: Color = Color::from_rgb8(0x98, 0x97, 0x1a);
    pub const NEUTRAL_YELLOW: Color = Color::from_rgb8(0xd7, 0x99, 0x21);
    pub const NEUTRAL_BLUE: Color = Color::from_rgb8(0x45, 0x85, 0x88);
    pub const NEUTRAL_PURPLE: Color = Color::from_rgb8(0xb1, 0x62, 0x86);
    pub const NEUTRAL_AQUA: Color = Color::from_rgb8(0x68, 0x9d, 0x6a);
    pub const NEUTRAL_ORANGE: Color = Color::from_rgb8(0xd6, 0x5d, 0x0e);
}

use gruvbox as gb;

// ============================================================================
// Roles
// ============================================================================

/// Window and sidebar.
pub const GENERAL_BG: Color = gb::DARK0_HARD;
/// Chat panes.
pub const BUFFER_BG: Color = gb::DARK0;
pub const TITLE_BAR_BG: Color = gb::DARK0_SOFT;
pub const INPUT_BG: Color = gb::DARK0_SOFT;
pub const BORDER: Color = gb::DARK1;
pub const BORDER_FOCUSED: Color = gb::DARK4;

pub const TEXT: Color = gb::LIGHT1;
pub const TEXT_SECONDARY: Color = gb::LIGHT4;
pub const TIMESTAMP: Color = gb::GRAY;
/// Joins, leaves and other "server" messages.
pub const SERVER_MESSAGE: Color = gb::BRIGHT_YELLOW;
pub const UNREAD: Color = gb::BRIGHT_ORANGE;
pub const ACCENT: Color = gb::BRIGHT_YELLOW;
pub const SUCCESS: Color = gb::BRIGHT_GREEN;
pub const ERROR: Color = gb::BRIGHT_RED;
pub const SELECTION: Color = gb::DARK2;
/// `inline code`
pub const CODE: Color = gb::BRIGHT_AQUA;
pub const CODE_BG: Color = gb::DARK1;
/// ||spoilers|| are drawn as a solid block until clicked.
pub const SPOILER: Color = gb::DARK2;
pub const SPOILER_REVEALED_BG: Color = gb::DARK1;
/// Sidebar marker for rooms where someone mentioned you.
pub const HIGHLIGHT: Color = gb::BRIGHT_RED;
/// Background tint behind lines that mention you.
pub const HIGHLIGHT_BG: Color = Color {
    a: 0.10,
    ..gb::BRIGHT_YELLOW
};

/// Nicknames get one of these, picked by a hash of the member's key.
const NICK_COLORS: [Color; 7] = [
    gb::BRIGHT_RED,
    gb::BRIGHT_GREEN,
    gb::BRIGHT_YELLOW,
    gb::BRIGHT_BLUE,
    gb::BRIGHT_PURPLE,
    gb::BRIGHT_AQUA,
    gb::BRIGHT_ORANGE,
];

// ============================================================================
// Fonts
// ============================================================================

/// Iosevka Term
pub const FONT: Font = Font::with_name("Iosevka Term");
pub const FONT_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..FONT
};
pub const FONT_BYTES: [&[u8]; 4] = [
    include_bytes!("../../fonts/IosevkaTerm-Regular.ttf"),
    include_bytes!("../../fonts/IosevkaTerm-Bold.ttf"),
    include_bytes!("../../fonts/IosevkaTerm-Italic.ttf"),
    include_bytes!("../../fonts/IosevkaTerm-BoldItalic.ttf"),
];
pub const TEXT_SIZE: f32 = 13.0;

/// The system's color emoji font used by name so text shaping doesn't have
/// to search every installed font for emoji glyphs
#[cfg(target_os = "windows")]
pub const EMOJI_FONT: Font = Font::with_name("Segoe UI Emoji");
#[cfg(target_os = "macos")]
pub const EMOJI_FONT: Font = Font::with_name("Apple Color Emoji");
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub const EMOJI_FONT: Font = Font::with_name("Noto Color Emoji");

// ============================================================================
// Theme
// ============================================================================

static THEME: LazyLock<Theme> = LazyLock::new(|| {
    Theme::custom(
        "Gruvbox Dark",
        iced::theme::Palette {
            background: BUFFER_BG,
            text: TEXT,
            primary: ACCENT,
            success: SUCCESS,
            warning: gb::BRIGHT_ORANGE,
            danger: ERROR,
        },
    )
});

/// The application theme. Widgets without an explicit style below fall back
/// to iced's defaults generated from this palette
pub fn theme() -> Theme {
    THEME.clone()
}

/// A stable color for a nickname, derived from the member's public key
pub fn nick_color(seed: &[u8]) -> Color {
    let hash = seed
        .iter()
        .fold(0_u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(*b)));
    usize::try_from(hash)
        .ok()
        .and_then(|h| h.checked_rem(NICK_COLORS.len()))
        .and_then(|i| NICK_COLORS.get(i))
        .copied()
        .unwrap_or(TEXT)
}

/// Text colors
pub mod text {
    use iced::Color;
    use iced::Theme;
    use iced::widget::text::Style;

    use super::{
        ERROR, HIGHLIGHT, SERVER_MESSAGE, SUCCESS, TEXT, TEXT_SECONDARY, TIMESTAMP, UNREAD,
    };

    const fn colored(color: Color) -> Style {
        Style { color: Some(color) }
    }

    pub const fn primary(_: &Theme) -> Style {
        colored(TEXT)
    }

    pub const fn secondary(_: &Theme) -> Style {
        colored(TEXT_SECONDARY)
    }

    pub const fn timestamp(_: &Theme) -> Style {
        colored(TIMESTAMP)
    }

    pub const fn server(_: &Theme) -> Style {
        colored(SERVER_MESSAGE)
    }

    pub const fn unread(_: &Theme) -> Style {
        colored(UNREAD)
    }

    pub const fn success(_: &Theme) -> Style {
        colored(SUCCESS)
    }

    pub const fn error(_: &Theme) -> Style {
        colored(ERROR)
    }

    pub fn nickname(color: Color) -> impl Fn(&Theme) -> Style {
        move |_| colored(color)
    }

    pub const fn highlight(_: &Theme) -> Style {
        colored(HIGHLIGHT)
    }
}

/// Backgrounds for the window, panes, title bars, and the composer
pub mod container {
    use iced::widget::container::Style;
    use iced::{Background, Border, Color, Theme, border};

    use super::{
        BORDER, BORDER_FOCUSED, BUFFER_BG, GENERAL_BG, INPUT_BG, TEXT, TEXT_SECONDARY, TITLE_BAR_BG,
    };

    pub fn general(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(GENERAL_BG)),
            text_color: Some(TEXT),
            ..Style::default()
        }
    }

    /// A chat pane. The focused pane gets a lighter border
    pub fn buffer(focused: bool) -> impl Fn(&Theme) -> Style {
        move |_| Style {
            background: Some(Background::Color(BUFFER_BG)),
            text_color: Some(TEXT),
            border: Border {
                radius: 4.0.into(),
                width: 1.0,
                color: if focused { BORDER_FOCUSED } else { BORDER },
            },
            ..Style::default()
        }
    }

    pub fn title_bar(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(TITLE_BAR_BG)),
            text_color: Some(TEXT_SECONDARY),
            border: Border {
                radius: border::top_left(4).top_right(4),
                width: 1.0,
                color: Color::TRANSPARENT,
            },
            ..Style::default()
        }
    }

    pub fn input_bar(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(INPUT_BG)),
            border: Border {
                radius: border::bottom_left(4).bottom_right(4),
                width: 1.0,
                color: Color::TRANSPARENT,
            },
            ..Style::default()
        }
    }

    /// Dims the screen behind a modal
    pub fn backdrop(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(Color::BLACK.scale_alpha(0.6))),
            ..Style::default()
        }
    }

    pub fn modal(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(GENERAL_BG)),
            text_color: Some(TEXT),
            border: Border {
                radius: 6.0.into(),
                width: 1.0,
                color: BORDER_FOCUSED,
            },
            ..Style::default()
        }
    }

    /// A message line that mentions the current user
    pub fn highlight(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(super::HIGHLIGHT_BG)),
            border: Border {
                radius: 2.0.into(),
                width: 0.0,
                color: Color::TRANSPARENT,
            },
            ..Style::default()
        }
    }

    /// The @-mention suggestion list above the composer
    pub fn suggestions(_: &Theme) -> Style {
        Style {
            background: Some(Background::Color(TITLE_BAR_BG)),
            text_color: Some(TEXT),
            border: Border {
                radius: 4.0.into(),
                width: 1.0,
                color: BORDER,
            },
            ..Style::default()
        }
    }
}

/// Sidebar entries and buttons
pub mod button {
    use iced::widget::button::{Status, Style};
    use iced::{Background, Border, Color, Shadow, Theme};

    use super::{BORDER_FOCUSED, TEXT, TEXT_SECONDARY, gruvbox as gb};

    fn button_style(text_color: Color, background: Color, border_color: Color) -> Style {
        Style {
            background: Some(Background::Color(background)),
            text_color,
            border: Border {
                radius: 4.0.into(),
                width: 1.0,
                color: border_color,
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }

    /// A room in the sidebar. `open`: shown in some pane; `focused`: shown in the
    /// focused pane.
    pub fn sidebar_buffer(open: bool, focused: bool) -> impl Fn(&Theme, Status) -> Style {
        move |_, status| {
            let background = match (status, open) {
                (Status::Hovered | Status::Pressed, _) => gb::DARK1,
                (_, true) => gb::DARK0_SOFT,
                (_, false) => Color::TRANSPARENT,
            };
            let border = if focused {
                BORDER_FOCUSED
            } else {
                Color::TRANSPARENT
            };
            button_style(TEXT, background, border)
        }
    }

    /// Title bar controls and sidebar actions
    pub fn secondary(_: &Theme, status: Status) -> Style {
        match status {
            Status::Hovered => button_style(TEXT, gb::DARK1, Color::TRANSPARENT),
            Status::Pressed => button_style(TEXT, gb::DARK2, Color::TRANSPARENT),
            Status::Active => button_style(TEXT_SECONDARY, Color::TRANSPARENT, Color::TRANSPARENT),
            Status::Disabled => button_style(
                TEXT_SECONDARY.scale_alpha(0.4),
                Color::TRANSPARENT,
                Color::TRANSPARENT,
            ),
        }
    }

    /// The one call-to-action (welcome screen)
    pub fn primary(_: &Theme, status: Status) -> Style {
        match status {
            Status::Hovered | Status::Pressed => {
                button_style(gb::DARK0_HARD, gb::BRIGHT_YELLOW, Color::TRANSPARENT)
            }
            Status::Active => button_style(gb::DARK0_HARD, gb::NEUTRAL_YELLOW, Color::TRANSPARENT),
            Status::Disabled => button_style(gb::DARK0_HARD, gb::DARK3, Color::TRANSPARENT),
        }
    }

    /// A row in the @-mention list; `selected` is the one Tab/Enter picks
    pub fn suggestion(selected: bool) -> impl Fn(&Theme, Status) -> Style {
        move |_, status| {
            let background = match (status, selected) {
                (Status::Hovered | Status::Pressed, _) | (_, true) => gb::DARK1,
                _ => Color::TRANSPARENT,
            };
            button_style(TEXT, background, Color::TRANSPARENT)
        }
    }
}

/// The composer and free-standing fields
pub mod text_input {
    use iced::widget::text_input::{Status, Style};
    use iced::{Background, Border, Color, Theme};

    use super::{
        ACCENT, BORDER_FOCUSED, BUFFER_BG, SELECTION, TEXT, TEXT_SECONDARY, TIMESTAMP,
        gruvbox as gb,
    };

    /// The message composer: borderless, sitting on the input bar
    pub fn composer(_: &Theme, _: Status) -> Style {
        Style {
            background: Background::Color(Color::TRANSPARENT),
            border: Border {
                radius: 0.0.into(),
                width: 0.0,
                color: Color::TRANSPARENT,
            },
            icon: TEXT_SECONDARY,
            placeholder: TIMESTAMP,
            value: TEXT,
            selection: SELECTION,
        }
    }

    /// Free-standing fields (nickname, room name, invite)
    pub fn field(_: &Theme, status: Status) -> Style {
        let border_color = match status {
            Status::Focused { .. } => ACCENT,
            Status::Hovered => BORDER_FOCUSED,
            Status::Active | Status::Disabled => gb::DARK2,
        };
        Style {
            background: Background::Color(BUFFER_BG),
            border: Border {
                radius: 4.0.into(),
                width: 1.0,
                color: border_color,
            },
            icon: TEXT_SECONDARY,
            placeholder: TIMESTAMP,
            value: TEXT,
            selection: SELECTION,
        }
    }
}

/// Thin scrollbars
pub mod scrollable {
    use iced::widget::scrollable::{Rail, Scroller, Status, Style, default};
    use iced::{Background, Border, Color, Theme};

    use super::gruvbox as gb;

    pub fn thin(theme: &Theme, status: Status) -> Style {
        let scroller_color = match status {
            Status::Dragged { .. } => gb::DARK4,
            Status::Hovered {
                is_vertical_scrollbar_hovered: true,
                ..
            } => gb::DARK3,
            _ => gb::DARK2,
        };
        let rail = Rail {
            background: None,
            border: Border::default(),
            scroller: Scroller {
                background: Background::Color(scroller_color),
                border: Border {
                    radius: 2.0.into(),
                    width: 0.0,
                    color: Color::TRANSPARENT,
                },
            },
        };
        Style {
            vertical_rail: rail,
            horizontal_rail: rail,
            ..default(theme, status)
        }
    }
}

/// Separators
pub mod rule {
    use iced::Theme;
    use iced::widget::rule::{FillMode, Style};

    use super::BORDER;

    pub fn separator(_: &Theme) -> Style {
        Style {
            color: BORDER,
            radius: 0.0.into(),
            fill_mode: FillMode::Full,
            snap: true,
        }
    }
}

/// Drag-and-drop highlights and split handles
pub mod pane_grid {
    use iced::widget::pane_grid::{Highlight, Line, Style};
    use iced::{Background, Border, Theme};

    use super::{ACCENT, BORDER_FOCUSED};

    pub fn primary(_: &Theme) -> Style {
        Style {
            hovered_region: Highlight {
                background: Background::Color(ACCENT.scale_alpha(0.08)),
                border: Border {
                    radius: 4.0.into(),
                    width: 1.0,
                    color: ACCENT,
                },
            },
            picked_split: Line {
                color: ACCENT,
                width: 2.0,
            },
            hovered_split: Line {
                color: BORDER_FOCUSED,
                width: 2.0,
            },
        }
    }
}
