//! The settings plugins declare (docs/specs/plugin-settings): the handle the
//! cluster settings route checks their keys against, and the delivery of their
//! values to the plugins that subscribed to `settings.changed`.
//!
//! A value comes from the register read the node already makes; delivery is an
//! in-memory event, so no request is made.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use oss_ext::manifest::{PluginSetting, SettingKind};
use oss_types::settings::{Kind, Scope, Setting, Source};

use crate::lifecycle_bus::Bus;

/// The event a plugin gets with its settings.
pub const EVENT: &str = "settings.changed";

/// One declared setting and the plugin that declared it.
struct Declared {
    plugin: String,
    setting: &'static Setting,
}

/// Every setting the loaded plugins declare, and what each plugin was last
/// told. Filled once, after the plugins load.
#[derive(Default)]
pub struct PluginSettings {
    declared: OnceLock<Vec<Declared>>,
    sent: Mutex<BTreeMap<String, String>>,
}

/// A manifest's setting as the registry's own definition. The strings are
/// leaked: once at start, at most 16 settings of each of at most 64 plugins.
fn definition(s: &PluginSetting) -> &'static Setting {
    fn leak(text: &str) -> &'static str {
        // LEAK: once at start, one string a declared setting.
        Box::leak(text.to_owned().into_boxed_str())
    }
    let kind = match s.kind() {
        SettingKind::Bool { default } => Kind::Bool { default: *default },
        SettingKind::Int { default, min, max } => Kind::Int {
            default: *default,
            min: *min,
            max: *max,
        },
        SettingKind::Choice { default, choices } => {
            let words: Vec<&'static str> = choices.iter().map(|c| leak(c)).collect();
            Kind::Choice {
                default: leak(default),
                // LEAK: once at start, at most 16 words a declared setting.
                choices: Box::leak(words.into_boxed_slice()),
            }
        }
    };
    // LEAK: once at start, one definition a declared setting.
    Box::leak(Box::new(Setting {
        key: leak(s.key()),
        kind,
        scope: Scope::Node,
        dynamic: s.dynamic(),
        doc: leak(s.doc()),
    }))
}

fn default_text(kind: &Kind) -> String {
    match kind {
        Kind::Bool { default } => default.to_string(),
        Kind::Int { default, .. } => default.to_string(),
        Kind::Long { default, .. } => default.to_string(),
        Kind::Str { default } | Kind::Choice { default, .. } => (*default).to_owned(),
    }
}

impl PluginSettings {
    /// Keeps the settings `plugins` declare (plugin id, its settings). Only the
    /// first call has an effect.
    pub fn declare<'a>(&self, plugins: impl IntoIterator<Item = (&'a str, &'a [PluginSetting])>) {
        let all: Vec<Declared> = plugins
            .into_iter()
            .flat_map(|(id, list)| {
                list.iter().map(move |s| Declared {
                    plugin: id.to_owned(),
                    setting: definition(s),
                })
            })
            .collect(); // ALLOC: once at start, at most 16 a plugin.
        let _ = self.declared.set(all);
    }

    /// The definition of a declared key, for the settings route's check.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&'static Setting> {
        self.declared
            .get()?
            .iter()
            .find(|d| d.setting.key == key)
            .map(|d| d.setting)
    }

    /// Iterates the loaded plugins' setting definitions.
    #[cfg(feature = "writer")]
    pub(crate) fn definitions(&self) -> impl Iterator<Item = &'static Setting> + '_ {
        self.declared
            .get()
            .into_iter()
            .flatten()
            .map(|entry| entry.setting)
    }

    /// The value in force for `setting` in `source`: the register's when it
    /// parses, else the default.
    fn effective(setting: &Setting, source: &dyn Source) -> String {
        match source.value(setting.key) {
            Some(v) if setting.check(v).is_ok() => v.trim().to_owned(),
            _ => default_text(&setting.kind),
        }
    }

    /// Tells each plugin whose settings changed since it was last told, once
    /// the first time. A plugin that subscribed to nothing is passed over by
    /// the bus. Never blocks and makes no request.
    pub fn deliver(&self, source: &dyn Source, bus: &Bus, at_ms: u64) {
        let Some(all) = self.declared.get() else {
            return;
        };
        let mut by_plugin: BTreeMap<&str, BTreeMap<&str, String>> = BTreeMap::new();
        for d in all {
            by_plugin
                .entry(&d.plugin)
                .or_default()
                .insert(d.setting.key, Self::effective(d.setting, source));
        }
        let Ok(mut sent) = self.sent.lock() else {
            return;
        };
        for (plugin, values) in by_plugin {
            let data = json_object(&values);
            if sent.get(plugin).is_some_and(|last| *last == data) {
                continue;
            }
            bus.publish_data_to(plugin, EVENT, &data, at_ms);
            sent.insert(plugin.to_owned(), data); // ALLOC: one entry a plugin.
        }
    }
}

/// `values` as a JSON object of strings (keys and values are plain words,
/// quoted and escaped all the same).
fn json_object(values: &BTreeMap<&str, String>) -> String {
    fn quoted(out: &mut String, text: &str) {
        out.push('"');
        for c in text.chars() {
            match c {
                '"' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                c if c.is_control() => out.push(' '),
                c => out.push(c),
            }
        }
        out.push('"');
    }
    // ALLOC: one message a plugin, only when its values are checked.
    let mut out = String::from("{");
    for (i, (key, value)) in values.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        quoted(&mut out, key);
        out.push(':');
        quoted(&mut out, value);
    }
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_ext::manifest::Manifest;
    use std::sync::Arc;

    fn manifest() -> Manifest {
        Manifest::parse(
            br#"{"plugin":{"id":"geo","version":"1.0.0","api":"1.0"},
"points":[{"name":"lifecycle","version":1}],"events":["settings.changed"],
"settings":[{"key":"plugins.geo.size","type":"int","default":5,"min":1,"max":10,"dynamic":true,"doc":"size"},
{"key":"plugins.geo.mode","type":"choice","default":"a","choices":["a","b"],"doc":"mode"}]}"#,
        )
        .expect("manifest")
    }

    struct Sink(Mutex<Vec<(String, String)>>);
    impl crate::lifecycle_bus::Events for Sink {
        fn publish(&self, _e: &oss_ext::lifecycle::Event) {}
        fn publish_to(&self, plugin: &str, e: &oss_ext::lifecycle::Event) {
            assert_eq!(e.kind, EVENT);
            self.0
                .lock()
                .expect("sink")
                .push((plugin.to_owned(), e.data.clone()));
        }
    }

    fn rig() -> (PluginSettings, Bus, Arc<Sink>) {
        let m = manifest();
        let ps = PluginSettings::default();
        ps.declare([("geo", m.settings())]);
        let bus = Bus::default();
        let sink = Arc::new(Sink(Mutex::new(Vec::new())));
        assert!(bus.set(Arc::clone(&sink) as _));
        (ps, bus, sink)
    }

    #[test]
    fn a_declared_key_is_found_and_another_is_not() {
        let (ps, _, _) = rig();
        assert_eq!(ps.get("plugins.geo.size").map(|s| s.dynamic), Some(true));
        assert!(ps.get("plugins.geo.mode").is_some_and(|s| !s.dynamic));
        assert!(ps.get("plugins.geo.other").is_none());
        assert!(PluginSettings::default().get("plugins.geo.size").is_none());
    }

    #[test]
    fn the_defaults_are_sent_once_and_a_change_is_sent_when_it_happens() {
        let (ps, bus, sink) = rig();
        let mut reg: BTreeMap<String, String> = BTreeMap::new();
        ps.deliver(&reg, &bus, 1);
        ps.deliver(&reg, &bus, 2);
        reg.insert("plugins.geo.size".into(), "7".into());
        ps.deliver(&reg, &bus, 3);
        ps.deliver(&reg, &bus, 4);
        let got = sink.0.lock().expect("sink").clone();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(
            got[0].1,
            r#"{"plugins.geo.mode":"a","plugins.geo.size":"5"}"#
        );
        assert_eq!(
            got[1].1,
            r#"{"plugins.geo.mode":"a","plugins.geo.size":"7"}"#
        );
    }

    #[test]
    fn a_value_the_setting_refuses_is_the_default() {
        let (ps, bus, sink) = rig();
        let reg = BTreeMap::from([("plugins.geo.size".to_owned(), "99".to_owned())]);
        ps.deliver(&reg, &bus, 1);
        let got = sink.0.lock().expect("sink").clone();
        assert!(got[0].1.contains(r#""plugins.geo.size":"5""#), "{got:?}");
    }

    #[test]
    fn nothing_declared_sends_nothing() {
        let bus = Bus::default();
        PluginSettings::default().deliver(&BTreeMap::<String, String>::new(), &bus, 1);
    }
}
