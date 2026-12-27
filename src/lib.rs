use tracing_subscriber::EnvFilter;

mod app;
mod appearance;
mod composer;
mod identity;
mod model;
mod net;
mod protocol;
mod store;
mod ui;

pub const VERSION_AND_GIT_HASH: &str = match option_env!("VERSION_AND_GIT_HASH") {
    Some(value) => value,
    None => "unknown",
};

/// The release version, from the `VERSION` file
pub const VERSION: &str = env!("VERSION");

/// Short hash of the commit this build was made from
pub const GIT_HASH: &str = match option_env!("GIT_HASH") {
    Some(value) => value,
    None => "unknown",
};

pub fn init_logging() {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn,iridium=info"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();
}

/// Main run loop for the application
///
/// # Errors
///
/// Will return an error if any iced setup fails
pub fn run() -> iced::Result {
    let [regular, bold, italic, bold_italic] = appearance::theme::FONT_BYTES;

    iced::application(app::App::new, app::App::update, app::App::view)
        .title("iridium")
        .subscription(app::subscription)
        .theme(app::theme)
        .settings(iced::Settings {
            default_text_size: appearance::theme::TEXT_SIZE.into(),
            ..iced::Settings::default()
        })
        .font(regular)
        .font(bold)
        .font(italic)
        .font(bold_italic)
        .default_font(appearance::theme::FONT)
        .window_size((1100.0, 700.0))
        .run()
}
