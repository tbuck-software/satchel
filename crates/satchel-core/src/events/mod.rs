pub mod bus;

/// Accounts whose recorded OAuth scopes a token refresh changed. A static,
/// because refreshes run far from any [`bus::EventBus`].
pub static GRANTS_CHANGED: std::sync::LazyLock<tokio::sync::broadcast::Sender<String>> =
    std::sync::LazyLock::new(|| tokio::sync::broadcast::channel(32).0);
