//! The runner's backend over this node's own services: each action's effect
//! is the same code its route runs, with no request in between.

use std::sync::{Arc, OnceLock};

use oss_rest::{Local, Method};
use serde_json::{Value, json};

use super::backend::Backend;
use crate::alias_route::AliasService;
use crate::index_delete::DeleteService;
use crate::notifications_route::{Delivery, Notifier};
use crate::settings_route::SettingsService;

/// The effects of the actions a node can run so far.
pub struct NodeBackend {
    settings: Arc<SettingsService>,
    deletes: Arc<DeleteService>,
    aliases: Arc<AliasService>,
    notifier: Option<Arc<Notifier>>,
    local: OnceLock<Local>,
}

/// The only routes a background action calls.
pub const LOCAL_ROUTES: &[(Method, &str)] = &[
    (Method::Get, "/{index}/_settings"),
    (Method::Post, "/{index}/_rollover"),
    (Method::Put, "/_snapshot/{repo}/{name}"),
];

const ROLLOVER_ALIAS: &str = "plugins.index_state_management.rollover_alias";
const JSON: &str = "application/json";

impl NodeBackend {
    /// A backend whose block actions go through `settings`, whose delete
    /// goes through `deletes`, whose alias changes go through `aliases` and
    /// whose notifications go through `notifier` (none when they are off).
    #[must_use]
    pub fn new(
        settings: Arc<SettingsService>,
        deletes: Arc<DeleteService>,
        aliases: Arc<AliasService>,
        notifier: Option<Arc<Notifier>>,
    ) -> Self {
        Self {
            settings,
            deletes,
            aliases,
            notifier,
            local: OnceLock::new(),
        }
    }

    /// Gives the backend the server's own route handle, once the server
    /// is up; rollover and snapshot fail until then.
    pub fn attach(&self, local: Local) {
        let _ = self.local.set(local);
    }

    /// The route's reply when it is a 2xx; its error message otherwise.
    fn call(&self, method: Method, target: &str, body: &[u8]) -> Result<Value, String> {
        let local = self
            .local
            .get()
            .ok_or_else(|| "the node's routes are not up yet".to_owned())?;
        let ct = (!body.is_empty()).then_some(JSON);
        let reply = local
            .call(method, target, ct, body)
            .map_err(|e| format!("the call to [{target}] was refused: {e:?}"))?;
        let parsed: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        if (200..300).contains(&reply.status) {
            Ok(parsed)
        } else {
            let why = parsed["error"]["reason"].as_str().unwrap_or("it failed");
            Err(format!("[{target}] answered {}: {why}", reply.status))
        }
    }
}

/// Finds a setting by its dotted name in a settings reply, flat or nested.
fn setting<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    match v {
        Value::Object(m) => m
            .get(name)
            .and_then(Value::as_str)
            .or_else(|| {
                let (head, rest) = name.split_once('.')?;
                setting(m.get(head)?, rest).or_else(|| m.values().find_map(|c| setting(c, name)))
            })
            .or_else(|| m.values().find_map(|c| setting(c, name))),
        _ => None,
    }
}

impl Backend for NodeBackend {
    fn set_read_only(&self, index: &str, on: bool) -> Result<(), String> {
        self.settings.set_write_block(index, on)
    }

    fn set_replicas(&self, index: &str, n: u32) -> Result<(), String> {
        self.settings.set_replicas(index, n)
    }

    fn delete(&self, index: &str) -> Result<(), String> {
        self.deletes.delete_index(index)
    }

    fn set_alias(
        &self,
        index: &str,
        add: bool,
        alias: &str,
        write: Option<bool>,
    ) -> Result<(), String> {
        self.aliases.alter(index, add, alias, write)
    }

    fn rollover(&self, index: &str) -> Result<(), String> {
        let settings = self.call(Method::Get, &format!("/{index}/_settings"), b"")?;
        let alias = setting(&settings, ROLLOVER_ALIAS)
            .ok_or_else(|| format!("index [{index}] has no [{ROLLOVER_ALIAS}] setting"))?;
        let done = self.call(Method::Post, &format!("/{alias}/_rollover"), b"{}")?;
        if done["rolled_over"] == true {
            Ok(())
        } else {
            Err(format!("alias [{alias}] was not rolled over"))
        }
    }

    fn snapshot(&self, index: &str, repository: &str, name: &str) -> Result<(), String> {
        let body = json!({"indices": index, "ignore_unavailable": false,
            "include_global_state": false});
        match self.call(
            Method::Put,
            &format!("/_snapshot/{repository}/{name}"),
            body.to_string().as_bytes(),
        ) {
            Err(e) if e.contains("already exists") => Ok(()),
            other => other.map(|_| ()),
        }
    }

    fn notify(&self, channel: &str, text: &str) -> Result<(), String> {
        let notifier = self
            .notifier
            .as_ref()
            .ok_or_else(|| "notifications are off on this node".to_owned())?;
        delivered(channel, &notifier.send(channel, text))
    }
}

/// A delivery as a step's outcome: any 2xx is sent, anything else fails
/// naming the channel and the status the notifier reported.
fn delivered(channel: &str, sent: &Delivery) -> Result<(), String> {
    if (200..300).contains(&sent.status_code) {
        Ok(())
    } else {
        Err(format!(
            "the notification to channel [{channel}] failed: {} {}",
            sent.status_code, sent.status_text
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_is_found_flat_or_nested() {
        let flat = json!({"logs":{"settings":{ROLLOVER_ALIAS:"a"}}});
        let nested = json!({"logs":{"settings":{"index":{"plugins":{
            "index_state_management":{"rollover_alias":"b"}}}}}});
        assert_eq!(setting(&flat, ROLLOVER_ALIAS), Some("a"));
        assert_eq!(setting(&nested, ROLLOVER_ALIAS), Some("b"));
        assert_eq!(
            setting(&json!({"logs":{"settings":{}}}), ROLLOVER_ALIAS),
            None
        );
    }

    #[test]
    fn only_a_2xx_delivery_is_a_sent_notification() {
        let at = |code: u16, text: &str| Delivery {
            status_code: code,
            status_text: text.to_owned(),
        };
        assert_eq!(delivered("c1", &at(200, "OK")), Ok(()));
        assert_eq!(
            delivered("c1", &at(404, "not found")).unwrap_err(),
            "the notification to channel [c1] failed: 404 not found"
        );
    }
}
