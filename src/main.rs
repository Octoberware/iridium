mod app;
mod model;
mod net;
mod protocol;
mod ui;

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,p2p_chat=info".into()),
        )
        .init();

    iced::application(app::App::new, app::App::update, app::App::view)
        .title("Private rooms")
        .subscription(app::App::subscription)
        .theme(app::App::theme)
        .window_size((1000.0, 680.0))
        .run()
}
