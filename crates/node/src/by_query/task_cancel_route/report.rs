//! Write task groups as the owners answer, retaining only node failures.

use std::io::{self, Write};

use oss_rest::RestError;
use serde_json::{Value, json};

use super::Group;

pub(super) struct Report<W> {
    output: W,
    group: Group,
    first: bool,
    failures: Vec<Value>,
    write_error: Option<io::Error>,
}

impl<W: Write> Report<W> {
    pub(super) fn start(mut output: W, group: Group) -> Result<Self, RestError> {
        let open = match group {
            Group::Nodes => br#"{"nodes":{"#.as_slice(),
            Group::Parents => br#"{"tasks":{"#.as_slice(),
            Group::None => br#"{"tasks":["#.as_slice(),
        };
        output.write_all(open)?;
        Ok(Self {
            output,
            group,
            first: true,
            failures: Vec::new(),
            write_error: None,
        })
    }

    pub(super) fn record(&mut self, node: &str, body: &str) {
        if self.write_error.is_some() {
            return;
        }
        // ALLOC: one bounded, authenticated owner response decoded at a time.
        let parsed = serde_json::from_str::<Value>(body).ok();
        let Some(Value::Object(mut nodes)) =
            parsed.and_then(|mut value| value.get_mut("nodes").map(Value::take))
        else {
            self.fail(
                node,
                "the task cancellation response could not be read",
                false,
            );
            return;
        };
        let Some(mut record) = nodes.remove(node) else {
            return;
        };
        if self.group == Group::Nodes {
            self.write_entry(Some(node), &record);
            return;
        }
        if let Some(Value::Object(tasks)) = record.get_mut("tasks").map(Value::take) {
            for (id, task) in tasks {
                let key = (self.group == Group::Parents).then_some(id.as_str());
                self.write_entry(key, &task);
            }
        }
    }

    fn write_entry(&mut self, key: Option<&str>, value: &Value) {
        if self.write_error.is_some() {
            return;
        }
        let result = (|| -> io::Result<()> {
            if !self.first {
                self.output.write_all(b",")?;
            }
            if let Some(key) = key {
                serde_json::to_writer(&mut self.output, key).map_err(io::Error::other)?;
                self.output.write_all(b":")?;
            }
            serde_json::to_writer(&mut self.output, value).map_err(io::Error::other)
        })();
        self.first = false;
        // A disconnected client's receipt doesn't stop cancellation on peers
        // still to be contacted.
        self.write_error = result.err();
    }

    pub(super) fn fail(&mut self, node: &str, reason: &str, missing: bool) {
        // ALLOC: one bounded failure record per selected destination.
        let cause = if missing {
            json!({"type": "no_such_node_exception", "reason": format!("No such node [{node}]"), "node_id": node})
        } else {
            // Limit diagnostics returned by a failed remote transport.
            let detail: String = reason.chars().take(512).collect();
            json!({"type": "exception", "reason": detail})
        };
        self.fail_with(node, cause);
    }

    fn fail_with(&mut self, node: &str, cause: Value) {
        self.failures.push(json!({
            "type": "failed_node_exception",
            "reason": format!("Failed node [{node}]"),
            "node_id": node,
            "caused_by": cause,
        }));
    }

    pub(super) fn fail_response(&mut self, node: &str, body: &[u8]) {
        let parsed = (body.len() <= 4_096)
            .then(|| serde_json::from_slice::<Value>(body).ok())
            .flatten();
        match parsed.and_then(|mut response| response.get_mut("error").map(Value::take)) {
            Some(Value::Object(mut error)) => {
                error.remove("root_cause");
                self.fail_with(node, Value::Object(error));
            }
            _ => self.fail(
                node,
                "the task cancellation failure could not be read",
                false,
            ),
        }
    }

    pub(super) fn finish(mut self) -> Result<W, RestError> {
        if let Some(error) = self.write_error {
            return Err(error.into());
        }
        let close = if self.group == Group::None {
            b"]"
        } else {
            b"}"
        };
        self.output.write_all(close)?;
        if !self.failures.is_empty() {
            self.output.write_all(br#","node_failures":"#)?;
            serde_json::to_writer(&mut self.output, &self.failures).map_err(io::Error::other)?;
        }
        self.output.write_all(b"}")?;
        Ok(self.output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_peers_do_not_discard_the_successful_task_group() {
        let mut report = Report::start(Vec::new(), Group::Parents).unwrap();
        report.record("garbled", "{");
        report.record("empty", r#"{"nodes":{}}"#);
        report.fail_response("bad-error", br#"{"error":"invalid"}"#);
        report.fail_response("oversized", &[b' '; 4097]);
        report.record(
            "registered",
            r#"{"nodes":{"registered":{"tasks":{"registered:8":{"id":8},"registered:9":{"id":9}}}}}"#,
        );
        let body: Value = serde_json::from_slice(&report.finish().unwrap()).unwrap();
        assert_eq!(
            body["tasks"],
            json!({"registered:8": {"id": 8}, "registered:9": {"id": 9}})
        );
        let failures = body["node_failures"].as_array().unwrap();
        assert_eq!(failures.len(), 3);
        for (failure, id, reason) in [
            (&failures[0], "garbled", "response"),
            (&failures[1], "bad-error", "failure"),
            (&failures[2], "oversized", "failure"),
        ] {
            assert_eq!(
                *failure,
                json!({
                    "type": "failed_node_exception",
                    "reason": format!("Failed node [{id}]"),
                    "node_id": id,
                    "caused_by": {
                        "type": "exception",
                        "reason": format!("the task cancellation {reason} could not be read"),
                    },
                })
            );
        }
    }

    #[test]
    fn a_disconnected_client_receipt_stops_writing_remaining_peer_results() {
        #[derive(Default)]
        struct DisconnectAfterHeader {
            writes: usize,
        }
        impl Write for DisconnectAfterHeader {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                if self.writes == 1 {
                    return Ok(bytes.len());
                }
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut report = Report::start(DisconnectAfterHeader::default(), Group::None).unwrap();
        report.record(
            "first",
            r#"{"nodes":{"first":{"tasks":{"first:1":{"id":1},"first:2":{"id":2}}}}}"#,
        );
        report.record(
            "second",
            r#"{"nodes":{"second":{"tasks":{"second:1":{"id":1}}}}}"#,
        );
        assert_eq!(report.output.writes, 2);
        assert!(report.finish().is_err());
    }
}
