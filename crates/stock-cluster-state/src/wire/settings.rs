//! `Settings` on the wire (`Settings.readSettingsFromStream`,
//! `writeSettingsToStream`): a count, then each key and its value as a
//! generic value, which Java only ever writes as a string, a list of
//! strings, or null.
//!
//! A list item that is not a string is refused, though Java would read it
//! (it never writes one).
//!
//! Ported from `server/src/main/java/org/opensearch/common/settings/Settings.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Map;
use crate::wire::vec_for;

const WHAT: &str = "settings";

/// One setting's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingValue {
    /// A key set to null (`putNull`).
    Null,
    /// A single value.
    String(String),
    /// A list value (`putList`).
    List(Vec<String>),
}

/// Settings, keyed by their flat name, in wire order (Java's sorted order).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings(pub Map<String, SettingValue>);

impl Settings {
    /// No settings.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The single value of `key`, when it has one.
    pub fn get(&self, key: &str) -> Option<&str> {
        // ALLOC: none; the comparison borrows.
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| match v {
                SettingValue::String(s) => Some(s.as_str()),
                _ => None,
            })
    }

    /// Reads settings.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`StateError::Unsupported`] for a value that is
    /// not a string, a list of strings or null.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        // A setting is at least a key's length byte and a tag byte.
        let count = input.count(2, WHAT)?;
        let mut map = Map::new();
        for _ in 0..count {
            let key = input.string(WHAT)?;
            let value = match input.byte(WHAT)? {
                0xff => SettingValue::Null,
                0 => SettingValue::String(input.string(WHAT)?),
                7 => {
                    let n = input.count(2, WHAT)?;
                    let mut items = vec_for(n);
                    for _ in 0..n {
                        if input.byte(WHAT)? != 0 {
                            return Err(StateError::unsupported(WHAT, "a list item not a string"));
                        }
                        items.push(input.string(WHAT)?);
                    }
                    SettingValue::List(items)
                }
                other => return Err(StateError::unsupported(WHAT, format!("value type {other}"))),
            };
            map.insert(key, value);
        }
        Ok(Self(map))
    }

    /// Writes settings.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.count(self.0.len())?;
        for (key, value) in self.0.iter() {
            out.string(key)?;
            match value {
                SettingValue::Null => out.byte(0xff)?,
                SettingValue::String(s) => {
                    out.byte(0)?;
                    out.string(s)?;
                }
                SettingValue::List(items) => {
                    out.byte(7)?;
                    out.count(items.len())?;
                    for item in items {
                        out.byte(0)?;
                        out.string(item)?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_every_value_kind() {
        let settings = Settings(
            [
                ("a".to_owned(), SettingValue::String("1".into())),
                (
                    "b".to_owned(),
                    SettingValue::List(vec!["x".into(), "y".into()]),
                ),
                ("c".to_owned(), SettingValue::Null),
            ]
            .into_iter()
            .collect(),
        );
        let mut buf = Vec::new();
        settings.write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(Settings::read(&mut input).unwrap(), settings);
        assert_eq!(input.remaining(), 0);
        assert_eq!(settings.get("a"), Some("1"));
        assert_eq!(settings.get("b"), None);
        assert_eq!(Settings::empty().get("a"), None);
    }

    #[test]
    fn other_value_kinds_are_refused() {
        // One setting "k" = int 1.
        let int = [1, 1, b'k', 1, 0, 0, 0, 1];
        assert!(matches!(
            Settings::read(&mut Input::new(&int)),
            Err(StateError::Unsupported { .. })
        ));
        // One setting "k" = list of one int.
        let list = [1, 1, b'k', 7, 1, 1, 0, 0, 0, 1];
        assert!(Settings::read(&mut Input::new(&list)).is_err());
    }
}
