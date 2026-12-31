//! Compact JSON as `XContentBuilder` writes a mapping: members in the order
//! written, strings escaped as Jackson does, numbers as their Java text.

use oss_doc::mapping::json::{Json, write_str};

/// A JSON text being written; commas are placed as values follow values.
#[derive(Debug, Default)]
pub(crate) struct Out {
    text: String,
    /// Whether the open object or array already holds a value.
    filled: Vec<bool>,
    /// Whether a key was just written, so the next value follows it.
    after_key: bool,
}

impl Out {
    /// An empty text.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn separate(&mut self) {
        if self.after_key {
            self.after_key = false;
            return;
        }
        if let Some(filled) = self.filled.last_mut() {
            if *filled {
                self.text.push(',');
            }
            *filled = true;
        }
    }

    /// A member's key; its value comes next.
    pub(crate) fn key(&mut self, key: &str) {
        self.separate();
        write_str(&mut self.text, key);
        self.text.push(':');
        self.after_key = true;
    }

    /// `{`.
    pub(crate) fn begin_object(&mut self) {
        self.separate();
        self.text.push('{');
        self.filled.push(false);
    }

    /// `}`.
    pub(crate) fn end_object(&mut self) {
        self.filled.pop();
        self.text.push('}');
    }

    /// `[`.
    pub(crate) fn begin_array(&mut self) {
        self.separate();
        self.text.push('[');
        self.filled.push(false);
    }

    /// `]`.
    pub(crate) fn end_array(&mut self) {
        self.filled.pop();
        self.text.push(']');
    }

    /// A string value.
    pub(crate) fn string(&mut self, s: &str) {
        self.separate();
        write_str(&mut self.text, s);
    }

    /// A boolean value.
    pub(crate) fn bool(&mut self, b: bool) {
        self.raw(if b { "true" } else { "false" });
    }

    /// A value given as its JSON text (a number, `null`).
    pub(crate) fn raw(&mut self, text: &str) {
        self.separate();
        self.text.push_str(text);
    }

    /// A parsed value as `XContentBuilder.value(Object)` writes the map,
    /// list, string, number or boolean Jackson read: members in order.
    pub(crate) fn json(&mut self, v: &Json) {
        match v {
            Json::Null => self.raw("null"),
            Json::Bool(b) => self.bool(*b),
            Json::Num(t) => {
                let n = number(t);
                // Jackson quotes a double it cannot write as a number.
                if n.ends_with("Infinity") {
                    self.string(&n);
                } else {
                    self.raw(&n);
                }
            }
            Json::Str(s) => self.string(s),
            Json::Arr(items) => {
                self.begin_array();
                for item in items {
                    self.json(item);
                }
                self.end_array();
            }
            Json::Obj(members) => {
                self.begin_object();
                for (k, item) in members {
                    self.key(k);
                    self.json(item);
                }
                self.end_object();
            }
        }
    }

    /// The text written.
    pub(crate) fn finish(self) -> String {
        self.text
    }
}

/// A number as Jackson writes the value it read: an integer as written
/// (`-0` is the integer zero), a decimal as `Double.toString` prints it.
fn number(t: &str) -> String {
    if t == "-0" {
        // ALLOC: one byte.
        return "0".to_owned();
    }
    oss_doc::mapping::json::java_number(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_doc::mapping::json::parse;

    #[test]
    fn values_and_members_are_separated() {
        let mut out = Out::new();
        out.begin_object();
        out.key("a");
        out.begin_array();
        out.string("x\"y");
        out.bool(false);
        out.raw("1");
        out.end_array();
        out.key("b");
        out.json(&parse(br#"{"c":[1.50,{"d":null}],"e":true,"f":10}"#).unwrap());
        out.end_object();
        assert_eq!(
            out.finish(),
            r#"{"a":["x\"y",false,1],"b":{"c":[1.5,{"d":null}],"e":true,"f":10}}"#
        );
    }
}
