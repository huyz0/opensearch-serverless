//! Small pieces of the byte form shared by the codecs in the parent.

use crate::opcodec::{Cursor, put_str};

pub(super) fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

pub(super) fn put_bool(out: &mut Vec<u8>, v: bool) {
    out.push(u8::from(v));
}

pub(super) fn get_bool(c: &mut Cursor<'_>) -> Option<bool> {
    match c.u8()? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

pub(super) fn get_string(c: &mut Cursor<'_>) -> Option<String> {
    String::from_utf8(c.bytes()?.to_vec()).ok()
}

pub(super) fn put_opt_str(out: &mut Vec<u8>, v: Option<&str>) {
    out.push(u8::from(v.is_some()));
    if let Some(k) = v {
        put_str(out, k.as_bytes());
    }
}

pub(super) fn get_opt_str(c: &mut Cursor<'_>) -> Option<Option<String>> {
    match c.u8()? {
        0 => Some(None),
        1 => Some(Some(get_string(c)?)),
        _ => None,
    }
}

pub(super) fn finish<T>(c: &Cursor<'_>, value: T) -> Option<T> {
    c.0.is_empty().then_some(value)
}
