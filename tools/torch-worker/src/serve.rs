//! The request loop, over any model: the handshake, then `load` once and `forward` as often
//! as the node asks, until stdin ends.

use std::io::{Read, Write};

use crate::proto::{self, ProtoError, Request, Response};

/// A loaded model: what the loop needs of one.
pub trait Module {
    /// Runs `forward` on the inputs (a name and the values of a `[1, len]` int64 tensor).
    ///
    /// # Errors
    /// The model refuses the inputs or fails.
    fn forward(&self, inputs: &[(String, Vec<i64>)]) -> Result<Vec<proto::Out>, String>;
}

/// Serves requests until the node closes its end.
///
/// # Errors
/// The node broke the protocol (a bad frame, or a request before the handshake), or the
/// stream failed other than by ending.
pub fn run<M: Module>(
    mut input: impl Read,
    mut output: impl Write,
    load: &dyn Fn(&str) -> Result<M, String>,
) -> Result<(), ProtoError> {
    let mut module: Option<M> = None;
    let mut greeted = false;
    loop {
        let request = match proto::read_request(&mut input) {
            Ok(r) => r,
            // The node closed stdin: the normal end.
            Err(ProtoError::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let response = match request {
            Request::Hello(v) if v == proto::VERSION => {
                greeted = true;
                Response::Hello(proto::VERSION)
            }
            Request::Hello(_) => {
                proto::write_response(&mut output, &Response::Hello(proto::VERSION))?;
                return Err(ProtoError::Bad("the node speaks another protocol version"));
            }
            _ if !greeted => return Err(ProtoError::Bad("a request before the handshake")),
            Request::Load(path) => match load(&path) {
                Ok(m) => {
                    module = Some(m);
                    Response::Ok
                }
                Err(e) => Response::Err(e),
            },
            Request::Forward(inputs) => match module.as_ref() {
                None => Response::Err("no model is loaded".into()),
                Some(m) => match m.forward(&inputs) {
                    Ok(outs) => Response::Outputs(outs),
                    Err(e) => Response::Err(e),
                },
            },
        };
        proto::write_response(&mut output, &response)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Data, Out};

    struct Fake;

    impl Module for Fake {
        fn forward(&self, inputs: &[(String, Vec<i64>)]) -> Result<Vec<Out>, String> {
            if inputs.is_empty() {
                return Err("no inputs".into());
            }
            let sum: i64 = inputs.iter().flat_map(|(_, v)| v.iter()).sum();
            Ok(vec![Out {
                name: String::new(),
                group: 0,
                shape: vec![1],
                data: Data::I64(vec![sum]),
            }])
        }
    }

    fn load(path: &str) -> Result<Fake, String> {
        if path == "good" {
            Ok(Fake)
        } else {
            Err(format!("cannot load {path}"))
        }
    }

    /// Runs the loop over `requests` and returns what it answered and how it ended.
    fn session(requests: &[Request]) -> (Vec<Response>, Result<(), ProtoError>) {
        let mut wire = Vec::new();
        for r in requests {
            proto::write_request(&mut wire, r).unwrap();
        }
        let mut out = Vec::new();
        let end = run(wire.as_slice(), &mut out, &load);
        let mut answers = Vec::new();
        let mut cursor = out.as_slice();
        while !cursor.is_empty() {
            answers.push(proto::read_response(&mut cursor).unwrap());
        }
        (answers, end)
    }

    fn forward() -> Request {
        Request::Forward(vec![("a".into(), vec![1, 2]), ("b".into(), vec![4])])
    }

    #[test]
    fn a_session_loads_once_and_forwards_until_stdin_ends() {
        let (answers, end) = session(&[
            Request::Hello(proto::VERSION),
            Request::Load("good".into()),
            forward(),
            forward(),
        ]);
        assert!(end.is_ok());
        let sum = Response::Outputs(vec![Out {
            name: String::new(),
            group: 0,
            shape: vec![1],
            data: Data::I64(vec![7]),
        }]);
        assert_eq!(
            answers,
            [
                Response::Hello(proto::VERSION),
                Response::Ok,
                sum.clone(),
                sum
            ]
        );
    }

    #[test]
    fn a_failed_load_a_forward_without_a_model_and_a_model_error_are_answers_not_endings() {
        let (answers, end) = session(&[
            Request::Hello(proto::VERSION),
            forward(),
            Request::Load("bad".into()),
            Request::Load("good".into()),
            Request::Forward(vec![]),
        ]);
        assert!(end.is_ok());
        assert_eq!(answers[1], Response::Err("no model is loaded".into()));
        assert_eq!(answers[2], Response::Err("cannot load bad".into()));
        assert_eq!(answers[3], Response::Ok);
        assert_eq!(answers[4], Response::Err("no inputs".into()));
    }

    #[test]
    fn a_request_before_the_handshake_and_another_version_end_the_session() {
        let (answers, end) = session(&[Request::Load("good".into())]);
        assert!(answers.is_empty());
        assert!(matches!(
            end,
            Err(ProtoError::Bad("a request before the handshake"))
        ));
        let (answers, end) = session(&[Request::Hello(proto::VERSION + 1)]);
        assert_eq!(answers, [Response::Hello(proto::VERSION)]);
        assert!(matches!(
            end,
            Err(ProtoError::Bad("the node speaks another protocol version"))
        ));
    }

    #[test]
    fn a_broken_frame_ends_the_session_with_an_error() {
        let mut out = Vec::new();
        let end = run([0u8, 0, 0, 2, 99, 0].as_slice(), &mut out, &load);
        assert!(matches!(end, Err(ProtoError::Bad(_))));
    }
}
