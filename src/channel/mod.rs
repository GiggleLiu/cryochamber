pub mod store;
pub use store::MessageStore;

use anyhow::Result;

use crate::message::Message;

/// Message I/O for the local file-based store.
pub trait MessageChannel {
    /// Read unread messages from the channel.
    fn read_inbox(&self) -> Result<Vec<Message>>;

    /// Post a reply visible to humans.
    fn post_reply(&self, body: &str) -> Result<()>;
}
