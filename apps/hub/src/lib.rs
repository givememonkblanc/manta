pub mod domain;
pub mod server;

// Re-export domain modules for backwards-compatible imports.
pub use domain::{chat, files, pool};

pub use domain::chat::{ChatMessageEntry, HubChatBackend, HubChatManager, collect_turn_events};
pub use domain::files::{SharedFileEntry, SharedFileStore};
pub use domain::pool::DevicePool;
pub use rustcode_protocol::{DeviceView, HubUiEvent};
pub use server::{HubState, build_router};
