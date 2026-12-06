//! Typed dispatch for the REST point, using the common request and response codec.

use crate::{Failure, RestRequest, RestResponse, Status};
use oss_ext::rest::CodecError;

/// Decode a REST call with a body of at most `max_body_bytes`, run its handler,
/// and encode its complete response within `max_response_bytes`.
///
/// # Errors
///
/// The input cannot be decoded, the handler refuses it, or its response is
/// invalid or exceeds the ceiling.
pub fn serve_rest(
    input: &[u8],
    max_body_bytes: usize,
    max_response_bytes: usize,
    handler: impl FnOnce(RestRequest) -> Result<RestResponse, Failure>,
) -> Result<Vec<u8>, Failure> {
    let request = RestRequest::decode(input, max_body_bytes)
        .map_err(|_| Failure::new(Status::InvalidArgument, "invalid REST request"))?;
    handler(request)?
        .encode_bounded(max_response_bytes)
        .map_err(|error| match error {
            CodecError::Bound => Failure::new(Status::BufferTooSmall, "REST response is too large"),
            _ => Failure::new(Status::Module, "invalid REST response"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Method;

    #[test]
    fn rest_handler_gets_the_decoded_request_only_within_the_body_bound() {
        let mut request = RestRequest {
            method: Method::Put,
            tenant: "caller".into(),
            action: "write".into(),
            path_params: vec![("key".into(), "layout".into())],
            query: Vec::new(),
            headers: Vec::new(),
            body: b"ok".to_vec(),
        };
        let input = request.encode();
        let handler = |got| {
            assert_eq!(got, request);
            Ok(RestResponse {
                status: 200,
                headers: vec![("x".into(), "ok".into())],
                body: b"ok".to_vec(),
            })
        };
        let answer = serve_rest(&input, 2, 22, handler).expect("at the limit, including headers");
        assert_eq!(answer.len(), 22);
        assert_eq!(
            RestResponse::decode(&answer, 2)
                .expect("encoded response")
                .body,
            b"ok"
        );
        assert_eq!(
            serve_rest(&input, 2, 21, handler)
                .expect_err("one output byte over")
                .status,
            Status::BufferTooSmall
        );
        request.body.push(0);
        let error = serve_rest(&request.encode(), 2, 22, |_| {
            panic!("must refuse before dispatch")
        })
        .expect_err("one byte over");
        assert_eq!(error.status, Status::InvalidArgument);
    }
}
