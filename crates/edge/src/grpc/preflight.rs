//! Count vector representation costs on the protobuf wire before dynamic decoding allocates.

use prost_reflect::{Kind, MessageDescriptor};

use super::schema;
use super::status::{INVALID_ARGUMENT, RESOURCE_EXHAUSTED, Status};

// Dynamic float slots (including Vec growth), JSON slots and float text while both
// representations coexist. The public allocator test checks this conservative bound.
const COMPONENT_BYTES: usize = 2 * std::mem::size_of::<prost_reflect::Value>()
    + 2 * std::mem::size_of::<serde_json::Value>()
    + 48;
const MAX_DEPTH: usize = 100;

// DynamicMessage/JSON object headers and map entries are not proportional to packed bytes.
const MESSAGE_BYTES: usize = 2048;
const FIELD_BYTES: usize = 256;
// A decoded string, its JSON copy, and twice its worst escaped JSON text (6 bytes/byte).
const STRING_BYTES: usize = 14;

struct Estimate {
    used: usize,
    limit: usize,
    has_knn: bool,
}

impl Estimate {
    fn charge(&mut self, bytes: usize) -> Result<(), Status> {
        self.used = self.used.saturating_add(bytes);
        if self.has_knn && self.used > self.limit {
            return Err(Status::new(
                RESOURCE_EXHAUSTED,
                "SearchRequest knn representations exceed the reserved message memory",
            ));
        }
        Ok(())
    }
}

pub(super) fn search(message: &[u8], max_message: usize) -> Result<(), Status> {
    estimate(message, max_message.saturating_mul(4)).map(|_| ())
}

fn estimate(message: &[u8], limit: usize) -> Result<Estimate, Status> {
    let mut estimate = Estimate {
        used: message.len(),
        limit,
        has_knn: false,
    };
    walk(message, &schema::message("SearchRequest"), 0, &mut estimate)?;
    Ok(estimate)
}

fn malformed() -> Status {
    Status::new(INVALID_ARGUMENT, "the request message does not decode")
}

fn varint(bytes: &mut &[u8]) -> Result<u64, Status> {
    let mut out = 0u64;
    for shift in (0..70).step_by(7) {
        let (&byte, tail) = bytes.split_first().ok_or_else(malformed)?;
        *bytes = tail;
        if shift == 63 && byte > 1 {
            return Err(malformed());
        }
        out |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(out);
        }
    }
    Err(malformed())
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], Status> {
    let (head, tail) = bytes.split_at_checked(len).ok_or_else(malformed)?;
    *bytes = tail;
    Ok(head)
}

fn walk(
    mut bytes: &[u8],
    descriptor: &MessageDescriptor,
    depth: usize,
    estimate: &mut Estimate,
) -> Result<(), Status> {
    if depth > MAX_DEPTH {
        return Err(malformed());
    }
    estimate.has_knn |= descriptor.full_name() == "org.opensearch.protobufs.KnnQuery";
    estimate.charge(MESSAGE_BYTES)?;
    while !bytes.is_empty() {
        estimate.charge(FIELD_BYTES)?;
        let key = varint(&mut bytes)?;
        let number = u32::try_from(key >> 3)
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(malformed)?;
        let wire = key & 7;
        let payload = match wire {
            0 => {
                varint(&mut bytes)?;
                &[][..]
            }
            1 => take(&mut bytes, 8)?,
            2 => {
                let len = usize::try_from(varint(&mut bytes)?).map_err(|_| malformed())?;
                take(&mut bytes, len)?
            }
            5 => take(&mut bytes, 4)?,
            _ => return Err(malformed()),
        };
        let field = descriptor.get_field(number);
        if descriptor.full_name() == "org.opensearch.protobufs.KnnQuery" && number == 2 {
            let count = match wire {
                2 if payload.len().is_multiple_of(4) => payload.len() / 4,
                5 => 1,
                _ => return Err(malformed()),
            };
            estimate.charge(count.saturating_mul(COMPONENT_BYTES))?;
        } else if wire == 2 {
            match field.map(|field| field.kind()) {
                Some(Kind::Message(nested)) => {
                    walk(payload, &nested, depth.saturating_add(1), estimate)?
                }
                Some(Kind::String | Kind::Bytes) | None => {
                    estimate.charge(payload.len().saturating_mul(STRING_BYTES))?
                }
                // A packed scalar can expand to a dynamic slot for each input byte.
                _ => estimate.charge(payload.len().saturating_mul(FIELD_BYTES))?,
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    use prost_reflect::DynamicMessage;
    use serde_json::json;

    fn request(n: usize) -> Vec<u8> {
        DynamicMessage::deserialize(
            schema::message("SearchRequest"),
            json!({"searchRequestBody":{"query":{"knn":{"field":"v","vector":vec![0.0;n],"k":1}}}}),
        )
        .expect("protojson")
        .encode_to_vec()
    }

    #[test]
    fn the_exact_reservation_and_decoder_depth_are_admitted() {
        let mut estimate = Estimate {
            used: 99,
            limit: 100,
            has_knn: true,
        };
        assert!(estimate.charge(1).is_ok());
        assert_eq!(
            estimate.charge(1).expect_err("past reservation").code,
            RESOURCE_EXHAUSTED
        );
        assert!(
            walk(
                &[],
                &schema::message("KnnQuery"),
                MAX_DEPTH,
                &mut Estimate {
                    used: 0,
                    limit: usize::MAX,
                    has_knn: false
                }
            )
            .is_ok()
        );
        // String escaping must be charged even when the packed vector itself is tiny.
        let message=DynamicMessage::deserialize(schema::message("SearchRequest"),json!({"searchRequestBody":{"query":{"knn":{"field":"\0".repeat(350_000),"vector":[1.0],"k":1}}}})).expect("protojson").encode_to_vec();
        assert_eq!(
            search(&message, 1 << 20)
                .expect_err("escaped field amplification")
                .code,
            RESOURCE_EXHAUSTED
        );
    }

    #[test]
    fn full_width_varints_and_unknown_fixed_fields_keep_their_wire_values() {
        let mut bytes = vec![0xff; 9];
        bytes.push(1);
        assert_eq!(varint(&mut bytes.as_slice()).expect("full u64"), u64::MAX);
        bytes[9] = 2;
        assert!(varint(&mut bytes.as_slice()).is_err());
        // A well-formed unknown fixed64 field is left to the normal subset validator.
        assert!(search(&[0xa1, 6, 0, 0, 0, 0, 0, 0, 0, 0], 1024).is_ok());
        assert!(
            search(&[0, 0], 1024).is_err(),
            "field number zero is never valid"
        );
    }

    #[test]
    fn packed_vectors_use_the_existing_reservation_before_decode() {
        let message = request(100);
        let limit = estimate(&message, usize::MAX)
            .expect("estimate")
            .used
            .div_ceil(4);
        assert!(search(&message, limit).is_ok());
        assert_eq!(
            search(&message, limit.saturating_sub(1))
                .expect_err("one past available memory")
                .code,
            RESOURCE_EXHAUSTED
        );
        assert_eq!(
            search(&request(262_000), 1 << 20)
                .expect_err("packed amplification")
                .code,
            RESOURCE_EXHAUSTED
        );
        assert!(search(&request(16_000), 1 << 20).is_ok());
    }

    #[test]
    fn malformed_wire_and_unpacked_floats_are_checked() {
        for bytes in [
            vec![0],
            vec![0x80],
            vec![0x80; 11],
            vec![0xff; 10],
            vec![0x0a, 0x80],
            vec![0x0a, 5, 0],
            vec![0x0b],
            vec![0x09, 0],
            vec![0x0d, 0],
        ] {
            assert_eq!(
                search(&bytes, 1024).expect_err("malformed").code,
                INVALID_ARGUMENT,
                "{bytes:?}"
            );
        }
        let descriptor = schema::message("KnnQuery");
        for bytes in [vec![0x15, 0, 0, 0, 0], vec![0x12, 4, 0, 0, 0, 0]] {
            assert!(
                walk(
                    &bytes,
                    &descriptor,
                    0,
                    &mut Estimate {
                        used: 0,
                        limit: MESSAGE_BYTES + FIELD_BYTES + COMPONENT_BYTES,
                        has_knn: false
                    }
                )
                .is_ok()
            );
            assert_eq!(
                walk(
                    &bytes,
                    &descriptor,
                    0,
                    &mut Estimate {
                        used: 0,
                        limit: MESSAGE_BYTES + FIELD_BYTES,
                        has_knn: false
                    }
                )
                .expect_err("no capacity")
                .code,
                RESOURCE_EXHAUSTED
            );
        }
        for bytes in [vec![0x12, 1, 0], vec![0x10, 1]] {
            assert_eq!(
                walk(
                    &bytes,
                    &descriptor,
                    0,
                    &mut Estimate {
                        used: 0,
                        limit: MESSAGE_BYTES + FIELD_BYTES + COMPONENT_BYTES,
                        has_knn: false
                    }
                )
                .expect_err("float wire type")
                .code,
                INVALID_ARGUMENT
            );
        }
        assert!(
            walk(
                &[],
                &descriptor,
                MAX_DEPTH.saturating_add(1),
                &mut Estimate {
                    used: 0,
                    limit: MESSAGE_BYTES + FIELD_BYTES + COMPONENT_BYTES,
                    has_knn: false
                }
            )
            .is_err()
        );
        // Unknown, well-formed fields are left to the normal decoder and subset check.
        assert!(search(&[0xf8, 7, 1], 1024).is_ok());
    }
}
