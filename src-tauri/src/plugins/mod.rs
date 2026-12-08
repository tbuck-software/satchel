pub mod api;
pub(crate) mod event_dispatch;
pub mod registry;
#[cfg(all(desktop, feature = "plugins"))]
pub mod runtime;
pub mod wire;
// Mobile and default desktop builds: same surface, nothing executes.
#[cfg(not(all(desktop, feature = "plugins")))]
#[path = "runtime_mobile.rs"]
pub mod runtime;
