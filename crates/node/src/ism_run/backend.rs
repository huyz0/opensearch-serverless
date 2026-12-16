//! What the runner asks of the node: the effects its actions have. A trait,
//! so the decision is tested with a fake and the node supplies the real one
//! over its own routes.

/// The node's side of the actions. An error is the reason a step failed.
pub trait Backend: Send + Sync {
    /// Blocks writes to `index` (`on`) or lifts the block.
    ///
    /// # Errors
    ///
    /// The reason the block could not be set.
    fn set_read_only(&self, index: &str, on: bool) -> Result<(), String>;

    /// Blocks reads and writes of `index` (`closed`) or lifts both blocks.
    ///
    /// # Errors
    ///
    /// The reason the blocks could not be set.
    fn set_closed(&self, _index: &str, _closed: bool) -> Result<(), String> {
        Err("the node cannot close or open an index yet".to_owned())
    }

    /// Sets `index.number_of_replicas` of `index` to `n`.
    ///
    /// # Errors
    ///
    /// The reason the setting could not be changed.
    fn set_replicas(&self, index: &str, n: u32) -> Result<(), String>;

    /// Deletes `index`, as `DELETE /{index}` does.
    ///
    /// # Errors
    ///
    /// The reason the index could not be deleted.
    fn delete(&self, index: &str) -> Result<(), String>;

    /// Adds `index` to `alias` (`add`) or removes it, as one action of
    /// `POST /_aliases` does; `write` is the `is_write_index` flag of an add.
    ///
    /// # Errors
    ///
    /// The reason the alias could not be changed.
    fn set_alias(
        &self,
        index: &str,
        add: bool,
        alias: &str,
        write: Option<bool>,
    ) -> Result<(), String>;

    /// Rolls over the alias `index` is the write index of (its
    /// `plugins.index_state_management.rollover_alias`), as
    /// `POST /{alias}/_rollover` does.
    ///
    /// # Errors
    ///
    /// The reason the index was not rolled over.
    fn rollover(&self, index: &str) -> Result<(), String>;

    /// Takes snapshot `name` of `index` into `repository`, as
    /// `PUT /_snapshot/{repository}/{name}` does; a snapshot that already
    /// exists is a success.
    ///
    /// # Errors
    ///
    /// The reason the snapshot was not taken.
    fn snapshot(&self, index: &str, repository: &str, name: &str) -> Result<(), String>;

    /// Sends `text` through the notification channel `channel`.
    ///
    /// # Errors
    ///
    /// The reason the message was not delivered.
    fn notify(&self, channel: &str, text: &str) -> Result<(), String>;
}

/// A backend that can do nothing: every action it is asked for fails.
pub struct Unsupported;

impl Backend for Unsupported {
    fn set_read_only(&self, _index: &str, _on: bool) -> Result<(), String> {
        Err("the node cannot set an index block yet".to_owned())
    }

    fn set_replicas(&self, _index: &str, _n: u32) -> Result<(), String> {
        Err("the node cannot set replicas yet".to_owned())
    }

    fn delete(&self, _index: &str) -> Result<(), String> {
        Err("the node cannot delete an index yet".to_owned())
    }

    fn set_alias(
        &self,
        _index: &str,
        _add: bool,
        _alias: &str,
        _write: Option<bool>,
    ) -> Result<(), String> {
        Err("the node cannot change an alias yet".to_owned())
    }

    fn rollover(&self, _index: &str) -> Result<(), String> {
        Err("the node cannot roll an alias over yet".to_owned())
    }

    fn snapshot(&self, _index: &str, _repository: &str, _name: &str) -> Result<(), String> {
        Err("the node cannot take a snapshot yet".to_owned())
    }

    fn notify(&self, _channel: &str, _text: &str) -> Result<(), String> {
        Err("the node cannot send a notification yet".to_owned())
    }
}
